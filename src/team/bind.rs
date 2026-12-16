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
    let binding = Binding::bind(message_config(&team, dir, worker)?, transport)?;
    for member in [&binding.dispatcher, &binding.worker] {
        launched(dir, member)?;
    }
    record_binding(&team, &path, &binding)?;
    Ok(
        json!({"binding":path,"dispatcher_session":binding.dispatcher.native_session,
        "worker_session":binding.worker.native_session}),
    )
}
/// The binding, then the worker's reference to it so its Hook callback can forward.
fn record_binding(team: &Team, path: &Path, binding: &Binding) -> Result<()> {
    model::write_new(path, &serde_json::to_vec_pretty(binding)?)?;
    feedback::model::write_binding_ref(
        &team.feedback_registry,
        &binding.worker.context.instance,
        path,
    )
}
fn binding_path(team: &Team, dir: &Path, worker: &str) -> Result<PathBuf> {
    if worker == team.dispatcher {
        return Err("bind a worker role, not the dispatcher".into());
    }
    team.role(worker)?;
    let path = role_dir(dir, worker).join("binding.json");
    if path.exists() {
        return Err("worker binding already exists; never overwritten".into());
    }
    Ok(path)
}
/// Socket, core id and core version for the message binding.
type Endpoint = (PathBuf, Option<String>, Option<String>);
fn endpoint(team: &Team) -> Result<Endpoint> {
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
fn peer(dir: &Path, role: &str) -> Result<Peer> {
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
fn launched(dir: &Path, member: &message::Member) -> Result<()> {
    let record = Record::load(&launch_root(dir, &member.context.registration.role))?;
    if !same_resource(&record, member) {
        return Err("bound Agent is not the resource launched by this team".into());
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
