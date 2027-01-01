//! Read-only binding integrity and trusted `session_store` inspection for `team status`.
use super::{
    Role, Team, role_dir,
    status::{BindingSummary, RoleFailure, SessionStoreSummary},
};
use crate::{
    config::AgentKind,
    feedback::{
        BindingRef, Context, model,
        summary::{format_io_error, format_json_error},
    },
    message::Binding,
    opencode::binding::Bound,
    record::Record,
    tool_policy::{self, Guard, Policy, SessionState},
};
use serde::de::DeserializeOwned;
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
};

pub(super) struct PeerSnapshot<'a> {
    pub(super) context: Option<&'a Context>,
    pub(super) handle: Option<&'a str>,
    pub(super) session: Option<&'a str>,
}

struct BindingExpectation<'a> {
    team: &'a Team,
    dir: &'a Path,
    binding_path: PathBuf,
    dispatcher: &'a PeerSnapshot<'a>,
    worker: &'a PeerSnapshot<'a>,
}

enum OptionalFile<T> {
    Missing,
    Present(T),
    Unreadable(String),
}

impl<T> OptionalFile<T> {
    fn into_option(self) -> Option<T> {
        match self {
            Self::Present(value) => Some(value),
            Self::Missing | Self::Unreadable(_) => None,
        }
    }
}

pub(super) fn inspect_binding(
    team: &Team,
    dir: &Path,
    role: &Role,
    dispatcher: &PeerSnapshot<'_>,
    worker: &PeerSnapshot<'_>,
    errors: &mut Vec<RoleFailure>,
) -> BindingSummary {
    if role.role == team.dispatcher {
        return BindingSummary::not_applicable();
    }
    let binding_path = role_dir(dir, &role.role).join("binding.json");
    let binding_file = read_optional_json::<Binding>(&binding_path, "binding.json");
    let ref_file = read_binding_ref(team, worker.context);
    let expected = BindingExpectation {
        team,
        dir,
        binding_path,
        dispatcher,
        worker,
    };
    classify_binding(&expected, binding_file, ref_file, errors)
}

fn read_binding_ref(team: &Team, worker: Option<&Context>) -> OptionalFile<BindingRef> {
    let Some(context) = worker else {
        return OptionalFile::Missing;
    };
    let dir = match model::instance_dir(&team.feedback_registry, &context.instance) {
        Ok(dir) => dir,
        Err(_) => return OptionalFile::Unreadable("invalid worker instance identifier".into()),
    };
    read_optional_json::<BindingRef>(&dir.join("binding-ref.json"), "binding-ref.json")
}

fn read_optional_json<T: DeserializeOwned>(path: &Path, label: &str) -> OptionalFile<T> {
    match fs::metadata(path) {
        Ok(meta) => read_regular_json(path, &meta, label),
        Err(error) if error.kind() == ErrorKind::NotFound => OptionalFile::Missing,
        Err(error) => OptionalFile::Unreadable(format_io_error(label, path, &error)),
    }
}

fn read_regular_json<T: DeserializeOwned>(
    path: &Path,
    meta: &fs::Metadata,
    label: &str,
) -> OptionalFile<T> {
    if !meta.is_file() {
        return OptionalFile::Unreadable(format!("{label} is not a regular file"));
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => return OptionalFile::Unreadable(format_io_error(label, path, &error)),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => OptionalFile::Present(value),
        Err(error) => OptionalFile::Unreadable(format_json_error(label, path, &error)),
    }
}

fn classify_binding(
    expected: &BindingExpectation<'_>,
    binding_file: OptionalFile<Binding>,
    ref_file: OptionalFile<BindingRef>,
    errors: &mut Vec<RoleFailure>,
) -> BindingSummary {
    if let Some(summary) = unreadable_binding(&binding_file, &ref_file, errors) {
        return summary;
    }
    classify_present_or_missing(expected, binding_file.into_option(), ref_file.into_option())
}

fn classify_present_or_missing(
    expected: &BindingExpectation<'_>,
    binding: Option<Binding>,
    binding_ref: Option<BindingRef>,
) -> BindingSummary {
    match (binding, binding_ref) {
        (None, None) => BindingSummary::unbound(),
        (Some(_), None) => {
            BindingSummary::partial(true, false, "binding.json exists without binding-ref.json")
        }
        (None, Some(_)) => {
            BindingSummary::partial(false, true, "binding-ref.json exists without binding.json")
        }
        (Some(binding), Some(binding_ref)) => {
            check_present_binding(expected, &binding, &binding_ref)
        }
    }
}

fn unreadable_binding(
    binding_file: &OptionalFile<Binding>,
    ref_file: &OptionalFile<BindingRef>,
    errors: &mut Vec<RoleFailure>,
) -> Option<BindingSummary> {
    let message = match (binding_file, ref_file) {
        (OptionalFile::Unreadable(first), OptionalFile::Unreadable(second)) => {
            format!("{first}; {second}")
        }
        (OptionalFile::Unreadable(error), _) => error.clone(),
        (_, OptionalFile::Unreadable(error)) => error.clone(),
        _ => return None,
    };
    errors.push(RoleFailure {
        stage: "binding",
        error: message.clone(),
    });
    Some(BindingSummary::unreadable(
        !matches!(binding_file, OptionalFile::Missing),
        !matches!(ref_file, OptionalFile::Missing),
        message,
    ))
}

fn check_present_binding(
    expected: &BindingExpectation<'_>,
    binding: &Binding,
    binding_ref: &BindingRef,
) -> BindingSummary {
    let detail = verify_binding_consistency(expected, binding, binding_ref).err();
    let facts = present_binding_facts(expected, binding, detail.is_none());
    match crate::authority::runtime::decide_binding_status(facts) {
        Ok(crate::decisions::lifecycle::BindingVerdict::Consistent) => BindingSummary::consistent(),
        Ok(_) => BindingSummary::conflict(
            detail.unwrap_or_else(|| "binding disagrees with launch or context facts".into()),
        ),
        Err(err) => BindingSummary::conflict(err.to_string()),
    }
}

fn present_binding_facts(
    expected: &BindingExpectation<'_>,
    binding: &Binding,
    checks_ok: bool,
) -> crate::decisions::lifecycle::BindingFacts {
    use crate::decisions::lifecycle::{BindingFacts, FilePresence};
    BindingFacts {
        is_dispatcher: false,
        binding_file: FilePresence::Present,
        binding_ref: FilePresence::Present,
        ref_target_matches: checks_ok,
        team_matches: checks_ok,
        config_peers_match: checks_ok,
        dispatcher_context_ok: checks_ok,
        dispatcher_has_handle: expected.dispatcher.handle.is_some(),
        dispatcher_handle_matches: expected.dispatcher.handle
            == Some(binding.dispatcher.handle.as_str()),
        dispatcher_session_ok: checks_ok,
        dispatcher_opencode_ok: checks_ok,
        worker_context_ok: checks_ok,
        worker_has_handle: expected.worker.handle.is_some(),
        worker_handle_matches: expected.worker.handle == Some(binding.worker.handle.as_str()),
        worker_session_ok: checks_ok,
        worker_opencode_ok: checks_ok,
    }
}

fn verify_binding_consistency(
    expected: &BindingExpectation<'_>,
    binding: &Binding,
    binding_ref: &BindingRef,
) -> std::result::Result<(), String> {
    verify_ref_target(&expected.binding_path, &binding_ref.binding)?;
    verify_binding_team(expected.team, expected.dir, binding)?;
    verify_binding_config_peers(binding)?;
    verify_bound_member("dispatcher", &binding.dispatcher, expected.dispatcher)?;
    verify_bound_member("worker", &binding.worker, expected.worker)
}

fn verify_binding_config_peers(binding: &Binding) -> std::result::Result<(), String> {
    if !peer_matches_member(&binding.config.dispatcher, &binding.dispatcher)
        || !peer_matches_member(&binding.config.worker, &binding.worker)
    {
        return Err("binding config peer disagrees with bound member identity".into());
    }
    Ok(())
}

fn peer_matches_member(peer: &crate::message::Peer, member: &crate::message::Member) -> bool {
    peer.instance == member.context.instance && peer.handle == member.handle
}

fn verify_ref_target(binding_path: &Path, ref_target: &Path) -> std::result::Result<(), String> {
    let expected = fs::canonicalize(binding_path)
        .map_err(|error| format_io_error("binding.json", binding_path, &error))?;
    let actual = fs::canonicalize(ref_target)
        .map_err(|error| format_io_error("binding-ref target", ref_target, &error))?;
    if actual != expected {
        return Err("binding-ref.json points to a different binding file".into());
    }
    Ok(())
}

fn verify_binding_team(
    team: &Team,
    dir: &Path,
    binding: &Binding,
) -> std::result::Result<(), String> {
    if binding.team != team.team
        || binding.config.runtime != team.runtime
        || binding.config.feedback_registry != team.feedback_registry
    {
        return Err("binding team/runtime/registry disagrees with team.json".into());
    }
    verify_binding_team_config(dir, binding.config.team_config.as_deref())
}

fn verify_binding_team_config(
    dir: &Path,
    team_config: Option<&Path>,
) -> std::result::Result<(), String> {
    let Some(path) = team_config else {
        return Ok(());
    };
    let team_path = dir.join("team.json");
    let expected = fs::canonicalize(&team_path)
        .map_err(|error| format_io_error("team.json", &team_path, &error))?;
    let actual = fs::canonicalize(path)
        .map_err(|error| format_io_error("binding team_config", path, &error))?;
    if actual != expected {
        return Err("binding team_config points to another team directory".into());
    }
    Ok(())
}

fn verify_bound_member(
    label: &str,
    member: &crate::message::Member,
    expected: &PeerSnapshot<'_>,
) -> std::result::Result<(), String> {
    let Some(context) = expected.context else {
        return Err(format!(
            "{label} context unavailable to verify binding identity"
        ));
    };
    if member.context != *context {
        return Err(format!(
            "binding {label} identity disagrees with role context"
        ));
    }
    verify_bound_fields(label, member, expected)
}

fn verify_bound_fields(
    label: &str,
    member: &crate::message::Member,
    expected: &PeerSnapshot<'_>,
) -> std::result::Result<(), String> {
    verify_bound_handle(label, &member.handle, expected.handle)?;
    verify_bound_session(label, member.native_session.as_deref(), expected.session)?;
    verify_bound_opencode(label, member, expected.session)
}

fn verify_bound_handle(
    label: &str,
    bound: &str,
    launched: Option<&str>,
) -> std::result::Result<(), String> {
    let Some(handle) = launched else {
        return Err(format!(
            "{label} launch handle unavailable to verify binding"
        ));
    };
    if bound != handle {
        return Err(format!(
            "binding {label} handle disagrees with launch record"
        ));
    }
    Ok(())
}

fn verify_bound_session(
    label: &str,
    bound: Option<&str>,
    registered: Option<&str>,
) -> std::result::Result<(), String> {
    if let Some(session) = bound
        && registered != Some(session)
    {
        return Err(format!(
            "binding {label} session disagrees with registered native session"
        ));
    }
    Ok(())
}

fn verify_bound_opencode(
    label: &str,
    member: &crate::message::Member,
    registered: Option<&str>,
) -> std::result::Result<(), String> {
    let is_opencode = member.context.registration.agent == AgentKind::OpenCode;
    match (is_opencode, &member.opencode) {
        (false, None) => Ok(()),
        (false, Some(_)) => Err(format!(
            "non-OpenCode {label} binding unexpectedly contains opencode identity"
        )),
        (true, None) => Err(format!(
            "OpenCode {label} binding missing local opencode identity"
        )),
        (true, Some(bound)) => verify_opencode_identity(label, member, bound, registered),
    }
}

fn verify_opencode_identity(
    label: &str,
    member: &crate::message::Member,
    bound: &Bound,
    registered: Option<&str>,
) -> std::result::Result<(), String> {
    if bound.instance != member.context.instance {
        return Err(format!(
            "binding {label} opencode.instance disagrees with context.instance"
        ));
    }
    if registered != Some(bound.session_id.as_str()) {
        return Err(format!(
            "binding {label} opencode.session_id disagrees with registered native session"
        ));
    }
    Ok(())
}

pub(super) fn inspect_session_store(
    role: &Role,
    launch_status: &str,
    record: Option<&Record>,
    session: Option<&str>,
    trusted_checker: Option<&Path>,
    errors: &mut Vec<RoleFailure>,
) -> SessionStoreSummary {
    let resolved = role.tool_policy.as_ref().map(|p| p.resolve(&role.cwd));
    let guard = record.and_then(|r| r.config.tool_guard.as_ref());
    if !has_session_store(resolved.as_ref(), guard) {
        return SessionStoreSummary::not_configured();
    }
    let Some(record) = record else {
        return missing_record_store(launch_status);
    };
    query_configured_store(
        role,
        resolved.as_ref(),
        record.config.tool_guard.as_ref(),
        session,
        trusted_checker,
        errors,
    )
}

fn has_session_store(resolved: Option<&Policy>, guard: Option<&Guard>) -> bool {
    let policy_has = resolved.is_some_and(|p| p.session_store.is_some());
    let guard_has = guard.is_some_and(|g| g.session_store.is_some());
    policy_has || guard_has
}

fn missing_record_store(launch_status: &str) -> SessionStoreSummary {
    if launch_status == "not_launched" {
        return SessionStoreSummary::not_launched();
    }
    SessionStoreSummary::unknown("launch record unavailable")
}

fn query_configured_store(
    role: &Role,
    resolved: Option<&Policy>,
    guard: Option<&Guard>,
    session: Option<&str>,
    trusted_checker: Option<&Path>,
    errors: &mut Vec<RoleFailure>,
) -> SessionStoreSummary {
    let guard = match verify_store_config(&role.agent, resolved, guard) {
        Ok(guard) => guard,
        Err(detail) => {
            errors.push(RoleFailure {
                stage: "session_store",
                error: detail.clone(),
            });
            return SessionStoreSummary::config_mismatch(detail);
        }
    };
    let Some(session) = session else {
        return SessionStoreSummary::awaiting_session();
    };
    let Some(verified_file) = open_verified_checker(&guard.checker, trusted_checker) else {
        return SessionStoreSummary::unknown(
            "checker not independently trusted via TOOL_RULE_HOOK_EXECUTABLE",
        );
    };
    run_trusted_query(&verified_file, guard, &role.agent, session, errors)
}

fn verify_store_config<'a>(
    agent: &AgentKind,
    resolved: Option<&Policy>,
    guard: Option<&'a Guard>,
) -> std::result::Result<&'a Guard, String> {
    if !matches!(agent, AgentKind::Codex | AgentKind::OpenCode) {
        return Err("session_store is only supported for codex and opencode".into());
    }
    let (Some(policy), Some(guard)) = (resolved, guard) else {
        return Err("session_store disagrees between team.json and launch record".into());
    };
    if !policy_matches_guard(policy, guard) {
        return Err("resolved checker/store/scope disagrees with launch record".into());
    }
    verify_scope_for_agent(agent, guard)?;
    Ok(guard)
}

fn policy_matches_guard(policy: &Policy, guard: &Guard) -> bool {
    policy.checker == guard.checker
        && policy.session_store == guard.session_store
        && policy.session_scope == guard.session_scope
}

fn verify_scope_for_agent(agent: &AgentKind, guard: &Guard) -> std::result::Result<(), String> {
    let scope_ok = match agent {
        AgentKind::Codex => guard.session_scope.is_none(),
        AgentKind::OpenCode => guard.session_scope.is_some(),
        AgentKind::Claude | AgentKind::Antigravity => false,
    };
    if !scope_ok {
        return Err("session_scope does not match role agent kind".into());
    }
    Ok(())
}

/// Open and verify both the caller-supplied trusted anchor and configured checker via `fstat`,
/// returning the already-open verified `File` for direct `/proc/self/fd/<fd>` execution (no TOCTOU).
pub(super) fn open_verified_checker(configured: &Path, trusted: Option<&Path>) -> Option<File> {
    let (trusted_file, expected) = open_executable_file(trusted?)?;
    let (_configured_file, actual) = open_executable_file(configured)?;
    if !same_inode(&expected, &actual) {
        return None;
    }
    require_proc_fd(trusted_file)
}

fn open_executable_file(path: &Path) -> Option<(File, fs::Metadata)> {
    if !path.is_absolute() {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    is_executable_meta(&meta).then_some((file, meta))
}

fn is_executable_meta(meta: &fs::Metadata) -> bool {
    meta.is_file() && meta.permissions().mode() & 0o111 != 0
}

fn same_inode(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn require_proc_fd(file: File) -> Option<File> {
    let fd_path = format!("/proc/self/fd/{}", file.as_raw_fd());
    Path::new(&fd_path).exists().then_some(file)
}

fn run_trusted_query(
    checker: &File,
    guard: &Guard,
    agent: &AgentKind,
    session: &str,
    errors: &mut Vec<RoleFailure>,
) -> SessionStoreSummary {
    match tool_policy::query_session(checker, guard, agent, session) {
        Ok(None) => SessionStoreSummary::unbound(),
        Ok(Some(state)) => summarize_session_state(&state),
        Err(detail) => {
            errors.push(RoleFailure {
                stage: "session_store",
                error: detail.into(),
            });
            SessionStoreSummary::query_failed(detail.into())
        }
    }
}

fn summarize_session_state(state: &SessionState) -> SessionStoreSummary {
    if state.ended {
        SessionStoreSummary::ended(state.revision)
    } else {
        SessionStoreSummary::bound(state.revision)
    }
}
