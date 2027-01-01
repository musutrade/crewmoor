use super::{Team, context, launch_root, load, role_dir};
use crate::{
    Result,
    config::Runtime,
    feedback::{self, model},
    message::{self, Binding, Peer, Transport},
    record::Record,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Bind one worker with the dispatcher. Errors if a session is not yet registered.
pub fn bind(dir: &Path, worker: &str, transport: &impl Transport) -> Result<Value> {
    let team = load(dir)?;
    let path = binding_path(&team, dir, worker)?;
    let _lock = take_role_lock(dir, worker)?;
    if path.symlink_metadata().is_ok() {
        return Err("worker binding already exists; never overwritten".into());
    }
    let binding = prepare_binding(&team, dir, worker, transport)?;
    commit_single_binding(&team, dir, &path, &binding, transport)?;
    Ok(
        json!({"binding":path,"dispatcher_session":binding.dispatcher.native_session,
        "worker_session":binding.worker.native_session}),
    )
}
fn take_role_lock(dir: &Path, role: &str) -> Result<Option<crate::record::Lock>> {
    let role_root = role_dir(dir, role);
    if role_root.is_dir() {
        return Ok(Some(crate::record::Lock::take(&role_root)?));
    }
    Ok(None)
}
fn commit_single_binding(
    team: &Team,
    dir: &Path,
    path: &Path,
    binding: &Binding,
    transport: &impl Transport,
) -> Result<()> {
    for member in [&binding.dispatcher, &binding.worker] {
        bind_codex_store(dir, member)?;
    }
    record_binding(team, path, binding)?;
    deliver_deferred_codex_prompts(dir, binding, transport)
}
/// Bind every unbound worker after an all-or-nothing preflight across dispatcher and pending roles.
/// Already-bound workers are reported without modifying their existing `binding.json`/`binding-ref`.
pub fn bind_all(dir: &Path, transport: &impl Transport) -> Result<Value> {
    let team = load(dir)?;
    let _locks = lock_worker_roles(&team, dir)?;
    let (already, pending) = partition_workers(&team, dir);
    if pending.is_empty() {
        return all_already_bound(&team, dir, &already);
    }
    let prepared = preflight_all(&team, dir, &pending, transport)?;
    commit_all(&team, dir, prepared, transport)
}
fn lock_worker_roles(team: &Team, dir: &Path) -> Result<Vec<crate::record::Lock>> {
    let mut names: Vec<&str> = team
        .roles
        .iter()
        .filter(|role| role.role != team.dispatcher)
        .map(|role| role.role.as_str())
        .collect();
    names.sort_unstable();
    let mut locks = Vec::new();
    for name in names {
        let root = role_dir(dir, name);
        if root.is_dir() {
            locks.push(crate::record::Lock::take(&root)?);
        }
    }
    Ok(locks)
}
fn commit_all(
    team: &Team,
    dir: &Path,
    prepared: Vec<(String, PathBuf, Binding)>,
    transport: &impl Transport,
) -> Result<Value> {
    let dispatcher_session = prepared[0].2.dispatcher.native_session.clone();
    bind_codex_store(dir, &prepared[0].2.dispatcher)?;
    let mut newly_bound = std::collections::BTreeMap::new();
    for (role, path, binding) in prepared {
        bind_codex_store(dir, &binding.worker)?;
        record_binding(team, &path, &binding)?;
        deliver_deferred_codex_prompts(dir, &binding, transport)?;
        newly_bound.insert(role, (path, binding.worker.native_session));
    }
    let bound_count = newly_bound.len();
    let workers = summarize_workers(team, dir, &newly_bound);
    Ok(json!({
        "team_dir": dir,
        "dispatcher_session": dispatcher_session,
        "bound_count": bound_count,
        "workers": workers,
    }))
}
fn deliver_deferred_codex_prompts(
    dir: &Path,
    binding: &Binding,
    transport: &impl Transport,
) -> Result<()> {
    deliver_dispatcher_codex_prompt(dir, binding, transport)?;
    super::prompt::deliver_bound_codex_prompt(dir, binding, &binding.worker, transport)?;
    Ok(())
}
fn deliver_dispatcher_codex_prompt(
    dir: &Path,
    binding: &Binding,
    transport: &impl Transport,
) -> Result<()> {
    let role = &binding.dispatcher.context.registration.role;
    let root = role_dir(dir, role);
    let _lock = if root.is_dir() {
        Some(crate::record::Lock::acquire(
            &root,
            std::time::Duration::from_secs(5),
        )?)
    } else {
        None
    };
    super::prompt::deliver_bound_codex_prompt(dir, binding, &binding.dispatcher, transport)?;
    Ok(())
}
fn prepare_binding(
    team: &Team,
    dir: &Path,
    worker: &str,
    transport: &impl Transport,
) -> Result<Binding> {
    let binding = Binding::bind(message_config(team, dir, worker)?, transport)?;
    for member in [&binding.dispatcher, &binding.worker] {
        launched(dir, member)?;
    }
    Ok(binding)
}
fn partition_workers(team: &Team, dir: &Path) -> (Vec<String>, Vec<String>) {
    let mut already = Vec::new();
    let mut pending = Vec::new();
    for role in team.ordered() {
        if role.role == team.dispatcher {
            continue;
        }
        if role_dir(dir, &role.role)
            .join("binding.json")
            .symlink_metadata()
            .is_ok()
        {
            already.push(role.role.clone());
        } else {
            pending.push(role.role.clone());
        }
    }
    (already, pending)
}
fn all_already_bound(team: &Team, dir: &Path, already: &[String]) -> Result<Value> {
    let ctx = context(dir, &team.dispatcher)?;
    let dispatcher_session = feedback::registered_session(&team.feedback_registry, &ctx)?;
    let workers: Vec<Value> = already
        .iter()
        .map(|role| already_bound_entry(dir, role))
        .collect();
    Ok(json!({
        "team_dir": dir,
        "dispatcher_session": dispatcher_session,
        "bound_count": 0,
        "workers": workers,
    }))
}
fn preflight_all(
    team: &Team,
    dir: &Path,
    pending: &[String],
    transport: &impl Transport,
) -> Result<Vec<(String, PathBuf, Binding)>> {
    check_pending_sessions(team, dir, pending)?;
    let mut failures = Vec::new();
    let dispatcher_ok = check_dispatcher_endpoint(team, dir, &pending[0], transport, &mut failures);
    let prepared =
        check_worker_endpoints(team, dir, pending, dispatcher_ok, transport, &mut failures);
    if !failures.is_empty() {
        return Err(format!(
            "team bind --all preflight failed (nothing written): {}",
            failures.join("; ")
        )
        .into());
    }
    Ok(prepared)
}
fn check_dispatcher_endpoint(
    team: &Team,
    dir: &Path,
    sample_worker: &str,
    transport: &impl Transport,
    failures: &mut Vec<String>,
) -> bool {
    let result = verify_endpoint(team, dir, sample_worker, true, transport);
    if let Err(error) = result {
        failures.push(format!("{}: {error}", team.dispatcher));
        return false;
    }
    true
}
fn check_worker_endpoints(
    team: &Team,
    dir: &Path,
    pending: &[String],
    dispatcher_ok: bool,
    transport: &impl Transport,
    failures: &mut Vec<String>,
) -> Vec<(String, PathBuf, Binding)> {
    let mut prepared = Vec::with_capacity(pending.len());
    for worker in pending {
        if !dispatcher_ok {
            if let Err(error) = verify_endpoint(team, dir, worker, false, transport) {
                failures.push(format!("{worker}: {error}"));
            }
            continue;
        }
        let path = role_dir(dir, worker).join("binding.json");
        match prepare_binding(team, dir, worker, transport) {
            Ok(binding) => prepared.push((worker.clone(), path, binding)),
            Err(error) => failures.push(format!("{worker}: {error}")),
        }
    }
    prepared
}
fn verify_endpoint(
    team: &Team,
    dir: &Path,
    worker: &str,
    is_dispatcher: bool,
    transport: &impl Transport,
) -> Result<()> {
    let member =
        Binding::verify_peer(message_config(team, dir, worker)?, is_dispatcher, transport)?;
    launched(dir, &member)
}
fn check_pending_sessions(team: &Team, dir: &Path, pending: &[String]) -> Result<()> {
    let mut missing = Vec::new();
    for role in std::iter::once(team.dispatcher.as_str()).chain(pending.iter().map(String::as_str))
    {
        if let Err(error) = check_role_session(team, dir, role) {
            missing.push(format!("{role}: {error}"));
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "team bind --all missing native sessions (nothing written): {}",
            missing.join("; ")
        )
        .into());
    }
    Ok(())
}
fn check_role_session(team: &Team, dir: &Path, role: &str) -> Result<()> {
    let ctx = context(dir, role)?;
    feedback::registered_session(&team.feedback_registry, &ctx)?
        .ok_or("native session not registered yet")?;
    feedback::require_unchanged(&team.feedback_registry, &ctx)
}
fn summarize_workers(
    team: &Team,
    dir: &Path,
    newly_bound: &std::collections::BTreeMap<String, (PathBuf, Option<String>)>,
) -> Vec<Value> {
    team.ordered()
        .into_iter()
        .filter(|role| role.role != team.dispatcher)
        .map(|role| match newly_bound.get(&role.role) {
            Some((path, session)) => json!({
                "role": role.role,
                "status": "bound",
                "binding": path,
                "worker_session": session,
            }),
            None => already_bound_entry(dir, &role.role),
        })
        .collect()
}
fn already_bound_entry(dir: &Path, role: &str) -> Value {
    json!({
        "role": role,
        "status": "already-bound",
        "binding": role_dir(dir, role).join("binding.json"),
    })
}
fn bind_codex_store(dir: &Path, member: &message::Member) -> Result<()> {
    let record = Record::load(&launch_root(dir, &member.context.registration.role))?;
    let Some(guard) = &record.config.tool_guard else {
        return Ok(());
    };
    if !guard.codex_uses_store(&record.config.agent) {
        return Ok(());
    }
    let session = member
        .native_session
        .as_deref()
        .ok_or("Codex native session missing")?;
    crate::tool_policy::bind_codex(guard, &record.config, session)
}
/// Publish the worker's Hook reference before the binding so a crash or failed write
/// never leaves a dispatchable `binding.json` without forwarding; roll back the newly
/// created reference if publishing `binding.json` fails.
fn record_binding(team: &Team, path: &Path, binding: &Binding) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(binding)?;
    let instance = &binding.worker.context.instance;
    feedback::model::write_binding_ref(&team.feedback_registry, instance, path).map_err(
        |error| {
            format!(
                "failed to publish worker binding-ref (binding not written; fix and retry team bind): {error}"
            )
        },
    )?;
    if let Err(error) = model::write_new(path, &bytes) {
        return Err(rollback_binding_ref(
            &team.feedback_registry,
            instance,
            error,
        ));
    }
    Ok(())
}
fn rollback_binding_ref(
    registry: &Path,
    instance: &str,
    error: Box<dyn std::error::Error>,
) -> Box<dyn std::error::Error> {
    match feedback::model::remove_binding_ref(registry, instance) {
        Ok(()) => format!(
            "failed to publish worker binding (rolled back binding-ref; fix and retry team bind): {error}"
        )
        .into(),
        Err(cleanup) => format!(
            "failed to publish worker binding ({error}) and failed to remove binding-ref ({cleanup}); inspect worker instance before retrying"
        )
        .into(),
    }
}
fn binding_path(team: &Team, dir: &Path, worker: &str) -> Result<PathBuf> {
    if worker == team.dispatcher {
        return Err("bind a worker role, not the dispatcher".into());
    }
    team.role(worker)?;
    let path = role_dir(dir, worker).join("binding.json");
    if path.symlink_metadata().is_ok() {
        return Err("worker binding already exists; never overwritten".into());
    }
    Ok(path)
}
/// Socket, core id and core version for the message binding.
pub(super) type Endpoint = (PathBuf, Option<String>, Option<String>);
pub(super) fn endpoint(team: &Team) -> Result<Endpoint> {
    if team.runtime == Runtime::Tui {
        return Ok((team.host()?.socket.clone(), None, None));
    }
    let app = team.app()?;
    // Same version form as the core status check: `hc 0.1.15` reports `0.1.15`.
    let version = team.runtime_version.strip_prefix("hc ");
    let version = version.unwrap_or(&team.runtime_version);
    Ok((app.socket, Some(app.core_id), Some(version.into())))
}
fn message_config(team: &Team, dir: &Path, worker: &str) -> Result<message::Config> {
    let (socket, core_id, core_version) = endpoint(team)?;
    Ok(message::Config {
        runtime: team.runtime.clone(),
        core_id,
        core_version,
        runtime_binary: team.runtime_binary.clone(),
        socket,
        feedback_registry: team.feedback_registry.clone(),
        team_config: Some(dir.join("team.json")),
        worker_constraint: None,
        dispatcher: peer(dir, &team.dispatcher)?,
        worker: peer(dir, worker)?,
    })
}
pub(super) fn peer(dir: &Path, role: &str) -> Result<Peer> {
    let context = context(dir, role)?;
    let record = Record::load(&launch_root(dir, role))?;
    let argv = (record.config.runtime == Runtime::Core).then(|| crate::core::launch_argv(&record));
    let launch = message::Launch {
        image: record.agent_image.clone(),
        native_image: record.native_image.clone(),
        argv,
    };
    Ok(Peer {
        instance: context.instance,
        handle: record.handle.ok_or("role has no returned pane")?,
        agent_executable: Some(record.config.agent_executable),
        launch: Some(launch),
    })
}
/// The bound pane/process must be exactly what this team directory launched.
pub(super) fn launched(dir: &Path, member: &message::Member) -> Result<()> {
    let role = &member.context.registration.role;
    let record = Record::load(&launch_root(dir, role))?;
    if !same_resource(&record, member) {
        return Err(
            format!("role {role}: bound Agent is not the resource launched by this team").into(),
        );
    }
    Ok(())
}
/// Core terminals have no pane ids: the launched generation and Agent process identify them.
fn same_resource(record: &Record, member: &message::Member) -> bool {
    if let Some(core) = &member.core {
        return record.created_ms == Some(core.created_ms)
            && record.handle.as_deref() == Some(member.handle.as_str())
            && record
                .agent_process
                .as_ref()
                .is_none_or(|p| p.same_process(&core.process));
    }
    record.terminal_id == member.terminal_id
        && record.workspace_id == member.workspace_id
        && same_agent(record.agent_process.as_ref(), member.process.as_ref())
}
/// The recorded launch process, when known, must still be the bound live process.
fn same_agent(
    recorded: Option<&crate::process::Identity>,
    bound: Option<&crate::process::Identity>,
) -> bool {
    match (recorded, bound) {
        (None, _) => true,
        (Some(recorded), Some(bound)) => recorded.same_process(bound),
        (Some(_), None) => false,
    }
}
