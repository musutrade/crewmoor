//! Herdr TUI host adapter implementation (`HostAdapter::HerdrTui`).

use super::{
    HostMessageEndpoint, HostReconcilePolicy,
    spec::{HostConfig, HostMemberState, HostMessageConfig, HostTeamConfig},
};
use crate::{
    Result,
    config::{AgentKind, Config, Host},
    decisions::capability_matrix::{
        CapabilityMatrix, CapsCompactAdmission, ContextMeter, EndpointIdentity, IdleGate,
        IntakeIdempotency, SessionIntegrity, ToolPolicyHost,
    },
    failure::NativeFailure,
    feedback::{Context, journal, model},
    message::{self, Binding, Member, Peer, Transport, antigravity::TriggerFailure},
    native::{Runner, strings, text},
    process,
    record::Record,
    team::Team,
    transport,
};
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const TUI_RECONCILE_WAIT: Duration = Duration::from_secs(15);
const DEFAULT_NATIVE_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn capabilities(agent: &AgentKind) -> CapabilityMatrix {
    let session_integrity = if *agent == AgentKind::Antigravity {
        SessionIntegrity::PreInvocationAtomic
    } else {
        SessionIntegrity::PreSubmitCheck
    };
    let supports_compact = *agent != AgentKind::OpenCode;
    let idle_gate = if supports_compact {
        IdleGate::HookOnly
    } else {
        IdleGate::None
    };
    let context_meter = if *agent == AgentKind::Antigravity {
        ContextMeter::NativeStepTokens
    } else {
        ContextMeter::Unknown
    };
    let intake_idempotency = if *agent == AgentKind::Antigravity {
        IntakeIdempotency::ReceiverDedup
    } else {
        IntakeIdempotency::AtMostOnce
    };
    CapabilityMatrix {
        session_integrity,
        idle_gate,
        tool_policy_host: ToolPolicyHost::FailClosed,
        context_meter,
        intake_idempotency,
        endpoint_identity: EndpointIdentity::UnixSocketInode,
        has_delivery_hold_window: false,
        supports_native_working_report: false,
        supports_interactive_compact: supports_compact,
    }
}

pub(super) fn validate_config(config: &Config) -> Result<()> {
    validate_tui_role_and_args(config)?;
    validate_tui_host_endpoint(config)?;
    validate_tui_placement(config)
}

fn validate_tui_role_and_args(config: &Config) -> Result<()> {
    if !config.role.starts_with(|c: char| c.is_ascii_lowercase()) {
        return Err("official agent name must start with a lowercase letter".into());
    }
    if config
        .agent_args
        .iter()
        .any(|arg| arg.chars().any(char::is_control))
    {
        return Err("official agent start rejects control bytes in arguments".into());
    }
    Ok(())
}

fn validate_tui_host_endpoint(config: &Config) -> Result<()> {
    let Some(host) = config.tui_host() else {
        return Ok(());
    };
    crate::config::absolute(&host.socket)?;
    if let Some(id) = &host.workspace_id {
        crate::config::native_id(id)?;
    }
    model::identifier(&host.server_version)
}

fn validate_tui_placement(config: &Config) -> Result<()> {
    if let Some(label) = config.tui_workspace_label() {
        crate::config::label(label)?;
    }
    if let Some(id) = config.tui_team_workspace() {
        crate::config::label(id)?;
        crate::config::native_id(id)?;
    }
    Ok(())
}

pub(super) fn validate_team(team: &Team) -> Result<()> {
    if let Some(host) = team.tui_host()
        && let Some(id) = host.workspace_id.as_deref()
    {
        crate::config::native_id(id)?;
    }
    Ok(())
}

pub(super) fn build_role_host_config(
    team: &Team,
    shared_workspace: Option<String>,
) -> Option<HostConfig> {
    Some(HostConfig::HerdrTui {
        host: team.tui_host().cloned(),
        workspace_label: team.tui_workspace_label().map(str::to_owned),
        team_workspace: shared_workspace,
    })
}

pub(super) fn shared_workspace(team: &Team, record: &Record) -> Result<Option<String>> {
    if team.host()?.workspace_id.is_some() {
        return Ok(None);
    }
    let id = record
        .tui_workspace_id()
        .ok_or("dispatcher workspace unknown")?;
    Ok(Some(id.to_owned()))
}

pub(super) fn spawn(record: &mut Record, runner: &impl Runner) -> Result<()> {
    crate::tui::create(record, runner)
}

pub(super) fn inspect(record: &mut Record, runner: &impl Runner) -> Result<()> {
    crate::tui::target(record, runner)?;
    crate::tui::observe(record, runner)
}

pub(super) fn guard_record(record: &Record) -> Result<()> {
    if record.server_owned != record.config.tui_host().is_none() {
        return Err("server ownership disagrees with launch mode".into());
    }
    record.binding()?;
    record.same_server()?;
    if Some(fs::metadata(record.socket())?.ino()) != record.socket_inode() {
        return Err("socket instance changed".into());
    }
    Ok(())
}

pub(super) fn terminate(record: &mut Record, runner: &impl Runner) -> Result<bool> {
    crate::tui::stop(record, runner)
}

pub(super) fn record_socket(record: &Record) -> PathBuf {
    if let Some(host) = record.config.tui_host() {
        return host.socket.clone();
    }
    record
        .root
        .join("config/herdr/sessions")
        .join(&record.session)
        .join("herdr.sock")
}

pub(super) fn message_endpoint(team: &Team) -> Result<HostMessageEndpoint> {
    Ok(HostMessageEndpoint {
        socket: team.host()?.socket.clone(),
        host_spec: Some(HostMessageConfig::HerdrTui {}),
    })
}

pub(super) fn same_launched_resource(record: &Record, member: &Member) -> bool {
    record.tui_terminal_id() == member.tui_terminal_id()
        && record.tui_workspace_id() == member.tui_workspace_id()
        && same_agent(record.agent_process.as_ref(), member.tui_process())
}

fn same_agent(recorded: Option<&process::Identity>, bound: Option<&process::Identity>) -> bool {
    match (recorded, bound) {
        (None, _) => true,
        (Some(recorded), Some(bound)) => recorded.same_process(bound),
        (Some(_), None) => false,
    }
}

pub(super) fn bind_member(
    config: &message::Config,
    context: Context,
    session: String,
    peer: &Peer,
    snapshot: &Value,
    opencode: Option<crate::opencode::binding::Bound>,
    transport_impl: &impl Transport,
) -> Result<Member> {
    let mut member = crate::message::tui::capture(
        config,
        context,
        session,
        peer,
        snapshot,
        opencode.as_ref().map(|e| &e.launcher),
        transport_impl,
    )?;
    member.opencode = opencode;
    Ok(member)
}

pub(super) fn verify_member_snapshot(member: &Member, value: &Value) -> Result<()> {
    let HostMemberState::HerdrTui {
        terminal_id,
        workspace_id,
        ..
    } = &member.host_member
    else {
        return Err("missing bound TUI location".into());
    };
    if terminal_id.is_none() || workspace_id.is_none() {
        return Err("missing bound TUI location".into());
    }
    crate::message::tui::session_matches(member, value)?;
    if text(value, "/pane_id")? != member.handle
        || value["terminal_id"].as_str() != terminal_id.as_deref()
        || value["workspace_id"].as_str() != workspace_id.as_deref()
    {
        return Err("bound Agent location changed".into());
    }
    Ok(())
}

pub(super) fn verify_member(
    config: &message::Config,
    member: &Member,
    snapshot: &Value,
    transport_impl: &impl Transport,
) -> Result<()> {
    verify_member_snapshot(member, snapshot)?;
    crate::message::tui::check_process(config, member, transport_impl)
}

pub(super) fn get_member_snapshot(
    config: &message::Config,
    handle: &str,
    transport_impl: &impl Transport,
) -> Result<Value> {
    Ok(transport_impl.call(config, &strings(&["agent", "get", handle]))?["agent"].clone())
}

pub(super) fn prompt_args(handle: &str, text: &str) -> Vec<String> {
    strings(&["agent", "prompt", handle, text])
}

pub(super) fn verify_prompt_acceptance(member: &Member, value: &Value) -> Result<Option<u64>> {
    if value["type"] != "agent_prompted" {
        return Err("missing native prompt acceptance".into());
    }
    verify_member_snapshot(member, &value["agent"])?;
    Ok(None)
}

pub(super) fn verify_bound_prompt_reply(reply: &Value) -> Result<()> {
    if reply["type"] != "agent_prompted" {
        return Err("Herdr did not acknowledge the deferred Codex initial prompt".into());
    }
    Ok(())
}

pub(super) fn is_container_busy(snapshot: &Value) -> bool {
    snapshot["screen_detection_skipped"] == true
        && matches!(
            snapshot["agent_status"].as_str(),
            Some("working" | "blocked")
        )
}

pub(super) fn compact_args(admission: CapsCompactAdmission, handle: &str) -> Result<Vec<String>> {
    match admission {
        CapsCompactAdmission::AllowHookVerified => {
            Ok(strings(&["agent", "prompt", handle, "/compact"]))
        }
        _ => Err("native container does not report idle or done; refusing /compact".into()),
    }
}

pub(super) fn verify_compact_acceptance(member: &Member, value: &Value) -> Result<Option<u64>> {
    if value["type"] != "agent_prompted" {
        return Err("missing native /compact prompt acceptance".into());
    }
    verify_member_snapshot(member, &value["agent"])?;
    Ok(None)
}

pub(super) fn reconcile_policy() -> HostReconcilePolicy {
    HostReconcilePolicy {
        wait_ms: u64::try_from(TUI_RECONCILE_WAIT.as_millis()).unwrap_or(u64::MAX),
    }
}

pub(super) fn require_reconcile_not_working(
    registry: &Path,
    recipient: &Member,
    session: &str,
    snapshot: &Value,
) -> Result<String> {
    if snapshot["screen_detection_skipped"] == true {
        return require_tui_native_state(snapshot);
    }
    let event = journal::latest_native_event(registry, &recipient.context.instance, session)?
        .ok_or(
            "Antigravity TUI state is unknown (no native Hook event); refusing reconciliation",
        )?;
    require_idle_stop_event(&event)?;
    Ok("hook-idle".into())
}

fn require_tui_native_state(snapshot: &Value) -> Result<String> {
    match snapshot["agent_status"].as_str() {
        Some(state @ ("idle" | "done")) => Ok(state.into()),
        Some("working" | "blocked") => Err(
            "bound Antigravity TUI agent reports working or blocked; refusing reconciliation"
                .into(),
        ),
        _ => Err("bound Antigravity TUI agent state is unknown; refusing reconciliation".into()),
    }
}

fn require_idle_stop_event(event: &journal::Event) -> Result<()> {
    if event.event != "Stop" {
        return Err(format!(
            "latest Antigravity native event is {} (not idle Stop); refusing reconciliation",
            event.event
        )
        .into());
    }
    if event.native.get("fully_idle").and_then(Value::as_bool) != Some(true) {
        return Err(
            "latest Antigravity native Stop does not report fullyIdle=true; refusing reconciliation"
                .into(),
        );
    }
    Ok(())
}

pub(super) fn is_receiver_working(registry: &Path, recipient: &Member, snapshot: &Value) -> bool {
    crate::message::antigravity::tui_working(registry, recipient, snapshot)
}

pub(super) fn trigger_antigravity(
    binding: &Binding,
    recipient: &Member,
    ticket: &str,
    transport_impl: &impl Transport,
) -> std::result::Result<(), TriggerFailure> {
    crate::message::antigravity::tui_trigger(binding, recipient, ticket, transport_impl)
}

pub(super) fn native_command(record: &Record, cmd: &mut Command) {
    cmd.args(["--session", &record.session]);
}

pub(super) fn boot_native(record: &Record) -> Result<process::Identity> {
    let child = spawn_server(record)?;
    crate::native::wait_socket(&record.socket())?;
    process::identity(child.id())
}

fn spawn_server(record: &Record) -> Result<std::process::Child> {
    Ok(server_command(record)?.spawn()?)
}

pub(super) fn server_command(record: &Record) -> Result<Command> {
    use std::os::unix::process::CommandExt;
    let log = fs::File::create(record.root.join("server.log"))?;
    let mut cmd = crate::native::command(record);
    cmd.arg("server")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .process_group(0);
    Ok(cmd)
}

pub(super) fn unwrap_payload(value: Value) -> Result<Value> {
    Ok(value.get("result").cloned().unwrap_or(value))
}

pub(super) fn transport_call_limit() -> Duration {
    DEFAULT_NATIVE_TIMEOUT
}

pub(super) fn transport_call_within(
    config: &message::Config,
    args: &[String],
    limit: Duration,
) -> Result<Value> {
    let mut cmd = crate::native::endpoint_command(&config.runtime_binary, &config.socket);
    let output = transport::output_piped(cmd.args(args), limit)?;
    if !output.status.success() {
        let value = serde_json::from_slice(&output.stderr).unwrap_or(Value::Null);
        return Err(NativeFailure::decode(&value).into());
    }
    crate::native::payload(
        serde_json::from_slice(&output.stdout)?,
        &crate::config::Runtime::Tui,
    )
}

pub(super) fn discover_team(
    binary: &Path,
    socket: &Path,
    workspace_id: Option<String>,
    workspace_label: Option<String>,
) -> Result<(HostTeamConfig, String)> {
    crate::config::absolute(socket)?;
    let status = tui_status(binary, socket)?;
    let mut found = tui_host(socket, &status)?;
    found.workspace_id = workspace_id;
    let version = found.server_version.clone();
    Ok((
        HostTeamConfig::HerdrTui {
            host: Some(found),
            workspace_label,
        },
        version,
    ))
}

fn tui_status(binary: &Path, socket: &Path) -> Result<Value> {
    let mut command = crate::native::endpoint_command(binary, socket);
    let output = transport::output(
        command.args(["status", "server", "--json"]),
        Duration::from_secs(10),
    )?;
    if !output.status.success() {
        return Err("TUI status server query failed; no team generated".into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn tui_host(socket: &Path, status: &Value) -> Result<Host> {
    if status["running"] != true {
        return Err("selected TUI server is not running".into());
    }
    let actual_socket = PathBuf::from(text(status, "/socket")?);
    same_socket(socket, &actual_socket)?;
    let server_version = text(status, "/version")?;
    model::identifier(&server_version)?;
    Ok(Host {
        socket: actual_socket,
        server_version,
        workspace_id: None,
    })
}

fn same_socket(selected: &Path, actual: &Path) -> Result<()> {
    crate::config::absolute(actual)?;
    if actual.canonicalize()? != selected.canonicalize()? {
        return Err("TUI status returned a different socket".into());
    }
    Ok(())
}

pub(super) fn validate_message_config(config: &message::Config) -> Result<()> {
    crate::config::absolute(&config.socket)?;
    if let Some(spec) = &config.host_spec
        && !spec.matches_runtime(&config.runtime)
    {
        return Err("message config host_spec does not match runtime=tui".into());
    }
    Ok(())
}

pub(super) fn deliver_deferred_prompt(
    record: &Record,
    prompt: &str,
    runner: &impl Runner,
) -> Result<()> {
    crate::team::prompt::deliver_tui(record, prompt, runner)
}
