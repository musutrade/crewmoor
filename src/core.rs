use crate::{
    Result, holders,
    native::{Runner, pid, strings, text},
    process,
    record::Record,
};
use serde_json::Value;

pub fn status(r: &Record, runner: &impl Runner) -> Result<Value> {
    let value = runner.call(r, &strings(&["server", "status"]))?;
    if value["version"].as_str() != r.config.runtime_version.strip_prefix("hc ") {
        return Err("core server version mismatch".into());
    }
    let server = r.server.as_ref().ok_or("missing core server identity")?;
    let actual = process::identity(pid(&value, "/pid")?)?;
    if !server.same_process(&actual) {
        return Err(format!(
            "native core server changed: {}",
            process::mismatch("core-server", server, &actual)
        )
        .into());
    }
    Ok(value)
}
pub fn create(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let value = status(r, runner)?;
    crate::app::check_host(r, &value)?;
    crate::app::check_layout(r, runner)?;
    r.container_id = Some(text(&value, "/core/id")?);
    request_agent(r, runner)?;
    if r.server_owned {
        capture_holders(r, runner)?;
    }
    Ok(())
}
fn request_agent(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let args = launch_args(r)?;
    r.request_issued = true;
    r.phase = crate::record::Phase::AgentRequestIntent;
    r.save()?;
    let value = runner.call(r, &args)?;
    r.accepted = Some(true);
    let handle = text(&value, "/address")?;
    if let Some(app) = &r.config.app {
        r.app_terminal = Some(format!("{}/{handle}", app.machine));
    }
    r.handle = Some(handle);
    r.save()
}
fn capture_holders(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let value = instance_status(r, runner)?;
    r.core_holders = Some(holders::read(&value)?);
    r.save()
}
fn instance_status(r: &Record, runner: &impl Runner) -> Result<Value> {
    let value = status(r, runner)?;
    if r.container_id.as_deref() != Some(text(&value, "/core/id")?.as_str()) {
        return Err("core instance changed".into());
    }
    Ok(value)
}
pub fn launch_args(r: &Record) -> Result<Vec<String>> {
    let mut args = strings(&[
        "run",
        "--bg",
        "--no-parent",
        "--no-notify",
        "--name",
        &r.config.scoped_name(),
        "--cwd",
    ]);
    args.push(r.config.cwd.display().to_string());
    args.extend(strings(&[
        "--label",
        &format!("crewmoor-owner={}", r.owner),
        "--label",
        &format!("crewmoor-team={}", r.config.team),
        "--label",
        &format!("crewmoor-role={}", r.config.role),
    ]));
    if let Some(app) = &r.config.app {
        let (space, tab) = app.local_ids()?;
        args.extend(strings(&[
            "--keep",
            "--label",
            &format!("herdr.space={space}"),
            "--label",
            &format!("herdr.tab={tab}"),
        ]));
    }
    if let Some(project) = &r.project {
        args.extend(strings(&[
            "--label",
            &format!("crewmoor-project={}", project.id),
        ]));
    }
    args.push("--".into());
    args.extend(launch_argv(r));
    Ok(args)
}
pub fn launch_argv(r: &Record) -> Vec<String> {
    if r.config.agent == crate::config::AgentKind::OpenCode {
        return crate::opencode::prepare::core_argv(r);
    }
    if r.config.app.is_some() || r.config.auto_compact_override.is_some() {
        return crate::app::child_argv(&r.config);
    }
    r.config.argv()
}
pub fn target(r: &Record, runner: &impl Runner) -> Result<Value> {
    let handle = r.handle.as_deref().ok_or("missing returned terminal")?;
    let value = runner.call(r, &strings(&["get", handle]))?;
    verify_target(r, &value)?;
    Ok(value)
}
pub fn inspect_target(r: &mut Record, runner: &impl Runner) -> Result<Value> {
    let handle = r.handle.as_deref().ok_or("missing returned terminal")?;
    let value = runner.call(r, &strings(&["get", handle]))?;
    verify_identity(r, &value)?;
    let generation = value["created_ms"].as_u64().ok_or("missing generation")?;
    if let Some(expected) = r.created_ms {
        if expected != generation {
            return Err("terminal generation changed".into());
        }
    } else {
        r.created_ms = Some(generation);
        r.save()?;
    }
    Ok(value)
}
pub fn verify_target(r: &Record, value: &Value) -> Result<()> {
    verify_identity(r, value)?;
    let generation = r.created_ms.ok_or("unknown terminal generation")?;
    if value["created_ms"].as_u64() != Some(generation) {
        return Err("terminal generation changed".into());
    }
    Ok(())
}
fn verify_identity(r: &Record, value: &Value) -> Result<()> {
    if Some(text(value, "/address")?) != r.handle {
        return Err("terminal changed".into());
    }
    if value["labels"]["crewmoor-owner"].as_str() != Some(&r.owner) {
        return Err("terminal owner changed".into());
    }
    if value["labels"]["crewmoor-team"].as_str() != Some(&r.config.team) {
        return Err("terminal team changed".into());
    }
    if value["argv"] != serde_json::to_value(launch_argv(r))? {
        return Err("terminal launch argv changed".into());
    }
    if value["cwd"].as_str() != r.config.cwd.to_str() {
        return Err("terminal cwd changed".into());
    }
    Ok(())
}
pub fn observe(r: &mut Record, value: Value) -> Result<()> {
    if r.config.agent == crate::config::AgentKind::OpenCode {
        r.opencode_native = Some(
            serde_json::json!({"source":"native-osc7501/core-terminal.get","scope":"terminal aggregate and native records; no selected-session proof","reported":value["reported"],"status":value["status"],"records":value["records"],"bound_session_state":"unknown"}),
        );
    }
    r.native_name = crate::native::optional_text(&value, "name")?.map(Into::into);
    let current = observed_process(r, &value)?;
    r.process_verified = process::remember(&mut r.agent_process, current)?;
    Ok(())
}
fn observed_process(r: &Record, value: &Value) -> Result<Option<process::Identity>> {
    if value["pid"].is_null() || value["state"] != "live" {
        return Ok(None);
    }
    let executable = crate::engine::launched_executable(r);
    Ok(Some(process::agent_identity(
        pid(value, "/pid")?,
        process::Expected::pick(r.agent_image.as_ref(), &executable),
        &r.config.cwd,
    )?))
}
pub fn stop(r: &mut Record, runner: &impl Runner) -> Result<bool> {
    if !r.server_owned && r.handle.is_none() {
        if !r.request_issued {
            return Ok(false);
        }
        return Err("App target unknown; terminal binding retained".into());
    }
    if r.handle.is_some() {
        stop_target(r, runner)?;
    }
    if !r.server_owned {
        return Ok(false);
    }
    stop_empty(r, runner)
}
fn stop_target(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let value = target(r, runner)?;
    let handle = r
        .handle
        .as_deref()
        .ok_or("missing returned terminal")?
        .to_owned();
    r.ending_process = r.agent_process.clone();
    r.save()?;
    if value["state"] == "live" {
        runner.call(r, &strings(&["kill", &handle]))?;
    }
    finish_terminal(r, &handle, runner)
}
fn finish_terminal(r: &mut Record, handle: &str, runner: &impl Runner) -> Result<()> {
    let finished = target(r, runner)?;
    if finished["state"] != "finished" {
        return Err("terminal exit unknown".into());
    }
    runner.call(r, &strings(&["rm", handle]))?;
    runner.absent(r, &strings(&["get", handle]))?;
    crate::engine::confirm_target_exit(r)?;
    r.phase = crate::record::Phase::TargetRemoved;
    r.save()
}
fn stop_empty(r: &mut Record, runner: &impl Runner) -> Result<bool> {
    let value = runner.call(r, &strings(&["ls", "--all"]))?;
    let list = value["terminals"]
        .as_array()
        .ok_or("missing terminal inventory")?;
    if !list.is_empty() {
        return Ok(false);
    }
    capture_holders(r, runner)?;
    r.guard()?;
    runner.call(r, &strings(&["server", "stop"]))?;
    Ok(true)
}
