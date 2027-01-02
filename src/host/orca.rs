//! Orca host adapter implementation (`HostAdapter::Orca`, `orca-ide v1.4.329+`).
//!
//! Uses only official `orca-ide` CLI primitives (`status`, `terminal create/show/send/close`)
//! with no local Unix socket, strict subprocess environment isolation, Hook-only Agent idle
//! gating (`AGENTS.md` §3), explicit `agent_prompt_blocked` refusal, and honest `old-host`
//! capability downgrade.

use super::{
    HostEndpointGuard, HostMessageEndpoint, HostReconcilePolicy,
    spec::{
        HostBindingState, HostConfig, HostMemberState, HostMessageConfig, HostRecordState,
        HostTeamConfig,
    },
};
use crate::{
    Result,
    config::{AgentKind, Config},
    decisions::capability_matrix::{
        CapabilityMatrix, CapsCompactAdmission, ContextMeter, EndpointIdentity, IdleGate,
        IntakeIdempotency, SessionIntegrity, ToolPolicyHost,
    },
    failure::NativeFailure,
    feedback::{Context, journal, model},
    message::{self, Binding, Member, NotStarted, Peer, Transport, antigravity::TriggerFailure},
    native::{Runner, optional_text, text},
    record::{Phase, Record},
    team::{Role, Team},
    transport,
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const ORCA_RECONCILE_WAIT: Duration = Duration::from_secs(15);
const DEFAULT_ORCA_TIMEOUT: Duration = Duration::from_secs(10);
const ORCA_SEND_TIMEOUT: Duration = Duration::from_secs(15);
const ORCA_WAIT_SUBMIT_SECS: &str = "2";
const PROMPT_DELIVERY_CAPABILITY: &str = "terminal.prompt-delivery.v1";

const ORCA_EXTRA_STRIP_ENVS: &[&str] = &[
    "HC_SOCKET",
    "HC_SESSION",
    "HC_TERMINAL_ID",
    "HC_TERMINAL_SOCKET",
    "HC_SCOPE",
    "HC_RUNTIME",
    "ORCA_ENVIRONMENT",
    "ORCA_PAIRING_CODE",
];

const ORCA_CLI_STRIP_ENVS: &[&str] = &[
    "HC_SOCKET",
    "HC_SESSION",
    "HC_TERMINAL_ID",
    "HC_TERMINAL_SOCKET",
    "HC_SCOPE",
    "HC_RUNTIME",
    "ORCA_ENVIRONMENT",
    "ORCA_PAIRING_CODE",
    "TERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "COLORTERM",
];

/// Capability matrix for Orca (`orca-ide v1.4.329+`).
///
/// Strictly declares `IdleGate::HookOnly` for every agent: `orca-ide terminal wait --for tui-idle`
/// observes terminal prompts, not native Agent state (`AGENTS.md` §3).
pub fn capabilities(agent: &AgentKind) -> CapabilityMatrix {
    capabilities_with_host(agent, false)
}

/// Capability matrix reflecting runtime `provider == "old-host"` downgrade to `AtMostOnce`.
pub fn capabilities_for_provider(agent: &AgentKind, provider: Option<&str>) -> CapabilityMatrix {
    capabilities_with_host(agent, provider == Some("old-host"))
}

pub(super) fn capabilities_for_record(
    agent: &AgentKind,
    record: Option<&Record>,
) -> CapabilityMatrix {
    let old_host = record.is_some_and(Record::orca_is_old_host);
    capabilities_with_host(agent, old_host)
}

fn capabilities_with_host(agent: &AgentKind, old_host: bool) -> CapabilityMatrix {
    let session_integrity = if *agent == AgentKind::Antigravity {
        SessionIntegrity::PreInvocationAtomic
    } else {
        SessionIntegrity::PreSubmitCheck
    };
    let context_meter = if *agent == AgentKind::Antigravity {
        ContextMeter::NativeStepTokens
    } else {
        ContextMeter::Unknown
    };
    let intake_idempotency = if old_host || *agent == AgentKind::OpenCode {
        IntakeIdempotency::AtMostOnce
    } else {
        IntakeIdempotency::ReceiverDedup
    };
    CapabilityMatrix {
        session_integrity,
        idle_gate: IdleGate::HookOnly,
        tool_policy_host: ToolPolicyHost::FailClosed,
        context_meter,
        intake_idempotency,
        endpoint_identity: EndpointIdentity::RuntimeHandle,
        has_delivery_hold_window: false,
        supports_native_working_report: false,
        supports_interactive_compact: *agent != AgentKind::OpenCode,
    }
}

pub(super) fn validate_selector(value: &str, label: &str, max_len: usize) -> Result<()> {
    if value.is_empty()
        || value.trim() != value
        || value.len() > max_len
        || value.starts_with('-')
        || value.chars().any(char::is_control)
    {
        return Err(format!(
            "invalid orca {label}: must be 1..={max_len} non-control characters without edge spaces or leading -"
        )
        .into());
    }
    Ok(())
}

pub(super) fn validate_config(config: &Config) -> Result<()> {
    reject_reserved_team_name(&config.team)?;
    let (worktree, environment) = config
        .orca_spec()
        .ok_or("runtime=orca config requires host_spec.kind=\"orca\" with worktree")?;
    validate_selector(worktree, "worktree", 512)?;
    validate_optional_environment(environment)?;
    crate::app::check_env_program()
}

fn reject_reserved_team_name(team_name: &str) -> Result<()> {
    if crate::authority::runtime::is_reserved_core_team_name(team_name.as_bytes())? {
        return Err("orca team name collides with reserved role artifact filename".into());
    }
    Ok(())
}

pub(super) fn config_extra_argv(config: &Config, native_args: &[String]) -> Vec<String> {
    if config.agent == AgentKind::Codex && !native_args.iter().any(|a| a == "--no-daemon") {
        return vec!["--no-daemon".into()];
    }
    Vec::new()
}

pub(super) fn validate_team(team: &Team) -> Result<()> {
    reject_reserved_team_name(&team.team)?;
    let (worktree, environment) = team
        .orca_spec()
        .ok_or("runtime=orca team requires host_spec.kind=\"orca\" with worktree")?;
    validate_selector(worktree, "worktree", 512)?;
    validate_optional_environment(environment)?;
    validate_role_worktrees(&team.roles)
}

fn validate_optional_environment(environment: Option<&str>) -> Result<()> {
    if let Some(env) = environment {
        validate_selector(env, "environment", 128)?;
    }
    Ok(())
}

fn validate_role_worktrees(roles: &[Role]) -> Result<()> {
    for role in roles {
        if let Some(override_wt) = role.orca_worktree() {
            validate_selector(override_wt, "role worktree", 512)?;
        }
    }
    Ok(())
}

pub(super) fn build_role_host_config(team: &Team, role: &Role) -> Result<Option<HostConfig>> {
    let (default_worktree, environment) = team
        .orca_spec()
        .ok_or("runtime=orca team missing host_spec")?;
    let worktree = role.orca_worktree().unwrap_or(default_worktree).to_owned();
    Ok(Some(HostConfig::Orca {
        worktree,
        environment: environment.map(str::to_owned),
    }))
}

pub(super) fn discover_team(
    binary: &Path,
    worktree: Option<String>,
    environment: Option<String>,
) -> Result<(HostTeamConfig, String)> {
    let worktree = worktree.ok_or("runtime=orca template requires worktree selector")?;
    validate_selector(&worktree, "worktree", 512)?;
    if let Some(env) = environment.as_deref() {
        validate_selector(env, "environment", 128)?;
    }
    let status = query_status_cli(binary, environment.as_deref())?;
    let version = parse_ready_status_version(&status)?;
    Ok((
        HostTeamConfig::Orca {
            worktree,
            environment,
        },
        version,
    ))
}

fn query_status_cli(binary: &Path, environment: Option<&str>) -> Result<Value> {
    let mut args = vec!["status".to_owned()];
    push_environment(&mut args, environment);
    args.push("--json".to_owned());
    run_orca_cli(binary, None, &args, DEFAULT_ORCA_TIMEOUT)
}

fn parse_ready_status_version(status: &Value) -> Result<String> {
    require_runtime_ready(status)?;
    let version = text(status, "/result/runtime/appVersion")?;
    model::identifier(&version)?;
    Ok(version)
}

pub(super) fn connect_instance(record: &mut Record, runner: &impl Runner) -> Result<()> {
    let (worktree, env) = record_orca_spec(record)?;
    record.phase = Phase::HostConnectIntent;
    record.save()?;
    let status = runner.call(record, &status_args(env.as_deref()))?;
    let (runtime_id, old_host) = parse_status_identity(&status)?;
    record.container_id = Some(runtime_id.clone());
    record.host_state = HostRecordState::Orca {
        terminal_handle: None,
        environment: env,
        worktree,
        runtime_id: Some(runtime_id),
        incarnation_id: None,
        worktree_id: None,
        pty_id: None,
        tab_id: None,
        execution_host_id: None,
        old_host: Some(old_host),
    };
    record.phase = Phase::HostConnected;
    record.save()
}

pub(super) fn spawn(record: &mut Record, runner: &impl Runner) -> Result<()> {
    let (worktree, env) = record_orca_spec(record)?;
    let (runtime_id, old_host) = check_spawn_status(record, env.as_deref(), runner)?;
    let args = build_spawn_args(record, &worktree, env.as_deref())?;
    record.request_issued = true;
    record.phase = Phase::AgentRequestIntent;
    record.save()?;
    let reply = runner.call(record, &args)?;
    record_created_terminal(record, &reply, &worktree, env, runtime_id, old_host)
}

fn check_spawn_status(
    record: &Record,
    env: Option<&str>,
    runner: &impl Runner,
) -> Result<(String, bool)> {
    let status = runner.call(record, &status_args(env))?;
    let (runtime_id, old_host) = parse_status_identity(&status)?;
    verify_recorded_runtime_id(record, &runtime_id)?;
    Ok((runtime_id, old_host))
}

fn build_spawn_args(record: &Record, worktree: &str, env: Option<&str>) -> Result<Vec<String>> {
    let command = build_launch_command(record)?;
    Ok(create_args(
        worktree,
        env,
        &record.config.role_label(),
        &command,
    ))
}

fn record_created_terminal(
    record: &mut Record,
    reply: &Value,
    worktree: &str,
    environment: Option<String>,
    runtime_id: String,
    old_host: bool,
) -> Result<()> {
    let terminal = terminal_object(reply)?;
    let handle = text(terminal, "/handle")?;
    let effective_runtime = resolve_create_runtime_id(reply, runtime_id)?;
    record.container_id = Some(effective_runtime.clone());
    record.accepted = Some(true);
    record.handle = Some(handle.clone());
    record.native_name = optional_text(terminal, "title")?.map(str::to_owned);
    record.host_state = build_orca_record_state(
        handle,
        terminal,
        worktree,
        environment,
        effective_runtime,
        old_host,
    )?;
    record.save()
}

fn resolve_create_runtime_id(reply: &Value, expected: String) -> Result<String> {
    if let Some(actual) = meta_runtime_id(reply)
        && actual != expected
    {
        return Err("Orca terminal create runtimeId disagrees with status".into());
    }
    Ok(expected)
}

fn build_orca_record_state(
    handle: String,
    terminal: &Value,
    worktree: &str,
    environment: Option<String>,
    runtime_id: String,
    old_host: bool,
) -> Result<HostRecordState> {
    Ok(HostRecordState::Orca {
        terminal_handle: Some(handle),
        environment,
        worktree: worktree.to_owned(),
        runtime_id: Some(runtime_id),
        incarnation_id: optional_string(terminal, "incarnationId")?,
        worktree_id: optional_string(terminal, "worktreeId")?,
        pty_id: optional_string(terminal, "ptyId")?,
        tab_id: optional_string(terminal, "tabId")?,
        execution_host_id: optional_string(terminal, "executionHostId")?,
        old_host: Some(old_host),
    })
}

fn optional_string(value: &Value, key: &str) -> Result<Option<String>> {
    Ok(optional_text(value, key)?.map(str::to_owned))
}

pub(super) fn inspect(record: &mut Record, runner: &impl Runner) -> Result<()> {
    let handle = record
        .handle
        .as_deref()
        .ok_or("missing returned Orca terminal handle")?
        .to_owned();
    let (_, env) = record_orca_spec(record)?;
    let reply = runner.call(record, &show_args(&handle, env.as_deref()))?;
    verify_show_reply(record, &reply)?;
    update_observed_fields(record, &reply)
}

fn update_observed_fields(record: &mut Record, reply: &Value) -> Result<()> {
    let terminal = terminal_object(reply)?;
    if let Some(title) = optional_text(terminal, "title")? {
        record.native_name = Some(title.to_owned());
    }
    fill_missing_orca_identity(record, terminal)?;
    record.process_verified = false;
    Ok(())
}

fn fill_missing_orca_identity(record: &mut Record, terminal: &Value) -> Result<()> {
    let HostRecordState::Orca {
        incarnation_id,
        worktree_id,
        pty_id,
        tab_id,
        execution_host_id,
        ..
    } = &mut record.host_state
    else {
        return Ok(());
    };
    fill_if_none(incarnation_id, optional_text(terminal, "incarnationId")?);
    fill_if_none(worktree_id, optional_text(terminal, "worktreeId")?);
    fill_if_none(pty_id, optional_text(terminal, "ptyId")?);
    fill_if_none(tab_id, optional_text(terminal, "tabId")?);
    fill_if_none(
        execution_host_id,
        optional_text(terminal, "executionHostId")?,
    );
    Ok(())
}

fn fill_if_none(slot: &mut Option<String>, candidate: Option<&str>) {
    if slot.is_none()
        && let Some(val) = candidate
    {
        *slot = Some(val.to_owned());
    }
}

pub(super) fn guard_record(record: &Record) -> Result<()> {
    if record.server_owned {
        return Err("Orca runtime never owns the host server".into());
    }
    record.binding()?;
    let (worktree, env) = record_orca_spec(record)?;
    check_orca_record_state(record, &worktree, env.as_deref())
}

fn check_orca_record_state(record: &Record, worktree: &str, env: Option<&str>) -> Result<()> {
    let HostRecordState::Orca {
        terminal_handle,
        environment,
        worktree: rec_worktree,
        runtime_id,
        ..
    } = &record.host_state
    else {
        return Err("record host_state does not match runtime=orca".into());
    };
    if *terminal_handle != record.handle {
        return Err("Orca record terminal_handle disagrees with record.handle".into());
    }
    let connected = !rec_worktree.is_empty() || record.handle.is_some() || runtime_id.is_some();
    if connected {
        verify_connected_orca_fields(
            record,
            rec_worktree,
            worktree,
            environment.as_deref(),
            env,
            runtime_id.as_deref(),
        )?;
    }
    Ok(())
}

fn verify_connected_orca_fields(
    record: &Record,
    rec_worktree: &str,
    worktree: &str,
    rec_env: Option<&str>,
    env: Option<&str>,
    runtime_id: Option<&str>,
) -> Result<()> {
    if rec_worktree != worktree {
        return Err("Orca record worktree disagrees with config".into());
    }
    if rec_env != env {
        return Err("Orca record environment disagrees with config".into());
    }
    if record.container_id.as_deref() != runtime_id {
        return Err("Orca record container_id disagrees with runtime_id".into());
    }
    Ok(())
}

pub(super) fn terminate(record: &mut Record, runner: &impl Runner) -> Result<bool> {
    let Some(handle) = record.handle.clone() else {
        if !record.request_issued {
            return Ok(false);
        }
        return Err("Orca terminal handle unknown; binding retained".into());
    };
    let (_, env) = record_orca_spec(record)?;
    stop_owned_terminal(record, &handle, env.as_deref(), runner)?;
    crate::engine::confirm_target_exit(record)?;
    record.phase = Phase::TargetRemoved;
    record.save()?;
    Ok(false)
}

fn stop_owned_terminal(
    record: &Record,
    handle: &str,
    env: Option<&str>,
    runner: &impl Runner,
) -> Result<()> {
    let show = runner.call(record, &show_args(handle, env));
    let terminal = match show {
        Err(error) if is_missing_terminal_error(error.as_ref()) => return Ok(()),
        Err(error) => return Err(error),
        Ok(reply) => {
            verify_show_reply(record, &reply)?;
            terminal_object(&reply)?.clone()
        }
    };
    if !is_terminal_live(&terminal) {
        return Ok(());
    }
    let close = runner.call(record, &close_args(handle, env))?;
    verify_close_reply(handle, &close)
}

fn verify_close_reply(handle: &str, reply: &Value) -> Result<()> {
    let close = reply
        .pointer("/result/close")
        .ok_or("missing result.close in Orca terminal close reply")?;
    if text(close, "/handle")? != handle {
        return Err("Orca terminal close returned a different handle".into());
    }
    if close.get("ptyKilled").and_then(Value::as_bool) != Some(true) {
        return Err("Orca terminal close did not confirm ptyKilled=true".into());
    }
    Ok(())
}

pub(super) fn message_endpoint(team: &Team) -> Result<HostMessageEndpoint> {
    let (_, env) = team
        .orca_spec()
        .ok_or("runtime=orca team missing host_spec")?;
    Ok(HostMessageEndpoint {
        socket: PathBuf::new(),
        host_spec: Some(HostMessageConfig::Orca {
            environment: env.map(str::to_owned),
            runtime_id: None,
        }),
    })
}

pub(super) fn validate_message_config(config: &message::Config) -> Result<()> {
    if !config.socket.as_os_str().is_empty() {
        return Err("runtime=orca message config must not specify a local Unix socket".into());
    }
    validate_message_host_spec(config)?;
    validate_message_peers(config)
}

fn validate_message_host_spec(config: &message::Config) -> Result<()> {
    let Some(spec) = &config.host_spec else {
        return Ok(());
    };
    if !spec.matches_runtime(&config.runtime) {
        return Err("message config host_spec does not match runtime=orca".into());
    }
    validate_optional_environment(spec.orca_environment())
}

fn validate_message_peers(config: &message::Config) -> Result<()> {
    for peer in [&config.dispatcher, &config.worker] {
        validate_selector(&peer.handle, "terminal handle", 128)?;
    }
    Ok(())
}

pub(super) fn prepare_binding_endpoint(
    config: &mut message::Config,
    transport_impl: &impl Transport,
) -> Result<HostBindingState> {
    let env = config.orca_environment().map(str::to_owned);
    let status = transport_impl.call(config, &status_args(env.as_deref()))?;
    let (runtime_id, _) = parse_status_identity(&status)?;
    if let Some(expected) = config.orca_runtime_id()
        && expected != runtime_id
    {
        return Err("Orca runtimeId differs from configured binding".into());
    }
    config.host_spec = Some(HostMessageConfig::Orca {
        environment: env.clone(),
        runtime_id: Some(runtime_id.clone()),
    });
    Ok(HostBindingState::Orca {
        environment: env,
        runtime_id: Some(runtime_id),
    })
}

/// Query live Orca runtime status to check whether the active host is `old-host`
/// (lacking `terminal.prompt-delivery.v1`).
pub fn is_live_old_host(config: &message::Config, transport_impl: &impl Transport) -> Result<bool> {
    let status = transport_impl.call(config, &status_args(config.orca_environment()))?;
    let (_, old_host) = parse_status_identity(&status)?;
    Ok(old_host)
}

pub(super) fn verify_instance(
    config: &message::Config,
    transport_impl: &impl Transport,
) -> Result<()> {
    let status = transport_impl.call(config, &status_args(config.orca_environment()))?;
    let (runtime_id, _) = parse_status_identity(&status)?;
    if let Some(expected) = config.orca_runtime_id()
        && expected != runtime_id
    {
        return Err("Orca runtimeId changed; refusing message".into());
    }
    Ok(())
}

pub(super) fn guard_binding_socket(binding: &Binding) -> Result<()> {
    let HostBindingState::Orca {
        environment,
        runtime_id,
    } = &binding.host_binding
    else {
        return Err("binding host_binding does not match runtime=orca".into());
    };
    if environment.as_deref() != binding.config.orca_environment() {
        return Err("Orca binding environment disagrees with config".into());
    }
    let pinned = runtime_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or("Orca binding missing pinned runtimeId; refusing message")?;
    if binding.config.orca_runtime_id() != Some(pinned) {
        return Err("Orca binding runtimeId disagrees with config".into());
    }
    Ok(())
}

pub(super) fn get_member_snapshot(
    config: &message::Config,
    handle: &str,
    transport_impl: &impl Transport,
) -> Result<Value> {
    transport_impl.call(config, &show_args(handle, config.orca_environment()))
}

pub(super) fn bind_member(
    context: Context,
    session: String,
    peer: &Peer,
    snapshot: &Value,
    opencode: Option<crate::opencode::binding::Bound>,
) -> Result<Member> {
    let terminal = terminal_object(snapshot)?;
    let handle = text(terminal, "/handle")?;
    if handle != peer.handle {
        return Err("Orca terminal handle disagrees with peer handle".into());
    }
    require_terminal_writable(terminal)?;
    let host_member = build_orca_member_state(handle.clone(), terminal)?;
    Ok(Member {
        context,
        handle,
        native_session: Some(session),
        opencode,
        host_member,
    })
}

fn build_orca_member_state(handle: String, terminal: &Value) -> Result<HostMemberState> {
    Ok(HostMemberState::Orca {
        terminal_handle: handle,
        incarnation_id: optional_string(terminal, "incarnationId")?,
        worktree_id: optional_string(terminal, "worktreeId")?,
        pty_id: optional_string(terminal, "ptyId")?,
        execution_host_id: optional_string(terminal, "executionHostId")?,
    })
}

pub(super) fn same_launched_resource(record: &Record, member: &Member) -> bool {
    let (
        HostRecordState::Orca {
            terminal_handle: rec_handle,
            incarnation_id: rec_inc,
            worktree_id: rec_wt,
            pty_id: rec_pty,
            execution_host_id: rec_host,
            ..
        },
        HostMemberState::Orca {
            terminal_handle: mem_handle,
            incarnation_id: mem_inc,
            worktree_id: mem_wt,
            pty_id: mem_pty,
            execution_host_id: mem_host,
        },
    ) = (&record.host_state, &member.host_member)
    else {
        return false;
    };
    record.handle.as_deref() == Some(member.handle.as_str())
        && rec_handle.as_deref() == Some(mem_handle.as_str())
        && mem_handle == &member.handle
        && optional_eq(rec_inc.as_deref(), mem_inc.as_deref())
        && optional_eq(rec_wt.as_deref(), mem_wt.as_deref())
        && optional_eq(rec_pty.as_deref(), mem_pty.as_deref())
        && optional_eq(rec_host.as_deref(), mem_host.as_deref())
}

fn optional_eq(expected: Option<&str>, actual: Option<&str>) -> bool {
    expected.is_none_or(|exp| actual == Some(exp))
}

pub(super) fn verify_member_snapshot(member: &Member, snapshot: &Value) -> Result<()> {
    let terminal = terminal_object(snapshot)?;
    require_terminal_writable(terminal)?;
    if text(terminal, "/handle")? != member.handle {
        return Err("bound Orca terminal handle changed".into());
    }
    verify_member_orca_fields(member, terminal)
}

fn verify_member_orca_fields(member: &Member, terminal: &Value) -> Result<()> {
    let HostMemberState::Orca {
        terminal_handle,
        incarnation_id,
        worktree_id,
        pty_id,
        execution_host_id,
    } = &member.host_member
    else {
        return Err("missing bound Orca terminal identity".into());
    };
    if terminal_handle != &member.handle {
        return Err("bound Orca terminal handle changed".into());
    }
    check_opt_field(terminal, "incarnationId", incarnation_id.as_deref())?;
    check_opt_field(terminal, "worktreeId", worktree_id.as_deref())?;
    check_opt_field(terminal, "ptyId", pty_id.as_deref())?;
    check_opt_field(terminal, "executionHostId", execution_host_id.as_deref())
}

fn check_opt_field(terminal: &Value, key: &str, expected: Option<&str>) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    if optional_text(terminal, key)? != Some(expected) {
        return Err(format!("bound Orca terminal {key} changed").into());
    }
    Ok(())
}

pub(super) fn prompt_args(handle: &str, text_payload: &str) -> Vec<String> {
    send_args(handle, text_payload, None, true, None)
}

/// Build deterministic retry arguments reusing an Orca-reported `--retry-request` UUID.
pub fn retry_prompt_args(
    handle: &str,
    text_payload: &str,
    environment: Option<&str>,
    retry_request: &str,
) -> Result<Vec<String>> {
    uuid::Uuid::parse_str(retry_request)
        .map_err(|_| "Orca --retry-request must be a valid Orca-issued UUID")?;
    Ok(send_args(
        handle,
        text_payload,
        environment,
        true,
        Some(retry_request),
    ))
}

fn send_args(
    handle: &str,
    text_payload: &str,
    environment: Option<&str>,
    wait_submit: bool,
    retry_request: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "terminal".into(),
        "send".into(),
        "--terminal".into(),
        handle.into(),
        "--text".into(),
        text_payload.into(),
        "--enter".into(),
    ];
    if wait_submit {
        args.extend(["--wait-submit".into(), ORCA_WAIT_SUBMIT_SECS.into()]);
    }
    if let Some(req_id) = retry_request {
        args.extend(["--retry-request".into(), req_id.into()]);
    }
    push_environment(&mut args, environment);
    args.push("--json".into());
    args
}

pub(super) fn deliver(
    config: &message::Config,
    args: &[String],
    transport_impl: &impl Transport,
) -> Result<Value> {
    let with_env = attach_config_environment(config, args);
    let is_retry = with_env.iter().any(|a| a == "--retry-request");
    match transport_impl.call(config, &with_env) {
        Ok(value) => Ok(value),
        Err(error) if !is_retry && is_old_host_wait_submit_refusal(error.as_ref()) => {
            let Some(fallback) = strip_wait_submit(&with_env) else {
                return Err(error);
            };
            transport_impl.call(config, &fallback)
        }
        Err(error) => Err(error),
    }
}

fn attach_config_environment(config: &message::Config, args: &[String]) -> Vec<String> {
    let Some(env) = config.orca_environment() else {
        return args.to_vec();
    };
    if args.iter().any(|a| a == "--environment") {
        return args.to_vec();
    }
    let mut out = args.to_vec();
    if out.last().map(String::as_str) == Some("--json") {
        let json_flag = out.pop();
        out.extend(["--environment".into(), env.into()]);
        if let Some(flag) = json_flag {
            out.push(flag);
        }
    } else {
        out.extend(["--environment".into(), env.into()]);
    }
    out
}

fn is_old_host_wait_submit_refusal(error: &(dyn std::error::Error + 'static)) -> bool {
    let Some(native) = error.downcast_ref::<NativeFailure>() else {
        return false;
    };
    let lower = native.message.to_ascii_lowercase();
    matches!(
        native.code.as_str(),
        "old_host" | "unsupported_host" | "unsupported_capability"
    ) || (lower.contains("old-host") && lower.contains("wait-submit"))
        || (lower.contains("older host") && lower.contains("wait-submit"))
}

fn strip_wait_submit(args: &[String]) -> Option<Vec<String>> {
    let pos = args.iter().position(|a| a == "--wait-submit")?;
    let mut out = Vec::with_capacity(args.len());
    out.extend_from_slice(&args[..pos]);
    let skip_end = (pos + 2).min(args.len());
    out.extend_from_slice(&args[skip_end..]);
    Some(out)
}

/// Returns `true` when an Orca `terminal send` reply came from a legacy `provider == "old-host"`.
pub fn is_old_host_send_reply(value: &Value) -> bool {
    value
        .pointer("/result/send/prompt/provider")
        .and_then(Value::as_str)
        == Some("old-host")
        || value
            .pointer("/result/send/provider")
            .and_then(Value::as_str)
            == Some("old-host")
}

/// Extracts the Orca-reported durable prompt request ID for explicit idempotent retry.
pub fn prompt_request_id(value: &Value) -> Option<&str> {
    value
        .pointer("/result/send/prompt/requestId")
        .or_else(|| value.pointer("/result/mutation/requestId"))
        .and_then(Value::as_str)
}

pub(super) fn verify_prompt_acceptance(handle: &str, value: &Value) -> Result<()> {
    let send = value
        .pointer("/result/send")
        .ok_or("missing result.send in Orca terminal send reply")?;
    if text(send, "/handle")? != handle {
        return Err("Orca terminal send returned a different handle".into());
    }
    if send.get("accepted").and_then(Value::as_bool) != Some(true) {
        return Err("Orca terminal send did not confirm accepted=true".into());
    }
    if !is_old_host_send_reply(value) {
        verify_modern_send_stages(send)?;
    }
    Ok(())
}

fn verify_modern_send_stages(send: &Value) -> Result<()> {
    let Some(stages) = send.pointer("/prompt/stages").and_then(Value::as_array) else {
        return Ok(());
    };
    let has_stage = stages
        .iter()
        .any(|stage| matches!(stage.as_str(), Some("input_accepted" | "turn_started")));
    if !has_stage {
        return Err("Orca terminal send prompt stages missing input_accepted/turn_started".into());
    }
    Ok(())
}

pub(super) fn verify_bound_prompt_reply(reply: &Value) -> Result<()> {
    let send = reply
        .pointer("/result/send")
        .ok_or("missing result.send in Orca deferred Codex prompt reply")?;
    if send.get("accepted").and_then(Value::as_bool) != Some(true) {
        return Err("Orca did not acknowledge the deferred Codex initial prompt".into());
    }
    Ok(())
}

pub(super) fn pre_submit_error_kind(
    error: &(dyn std::error::Error + 'static),
) -> Option<&'static str> {
    let native = error.downcast_ref::<NativeFailure>()?;
    match native.code.as_str() {
        "agent_prompt_blocked" | "agent_blocked" | "blocked" => Some("agent_blocked"),
        "terminal_handle_stale"
        | "terminal_not_found"
        | "not_found"
        | "invalid_argument"
        | "old_host"
        | "unsupported_host"
        | "unsupported_capability" => Some("rejected_before_submit"),
        _ => None,
    }
}

pub(super) fn compact_args(admission: CapsCompactAdmission, handle: &str) -> Result<Vec<String>> {
    match admission {
        CapsCompactAdmission::AllowHookVerified => Ok(prompt_args(handle, "/compact")),
        _ => Err("native Hook does not report idle; refusing /compact on Orca".into()),
    }
}

pub(super) fn verify_compact_acceptance(member: &Member, value: &Value) -> Result<Option<u64>> {
    verify_prompt_acceptance(&member.handle, value)?;
    Ok(None)
}

pub(super) fn reconcile_policy() -> HostReconcilePolicy {
    HostReconcilePolicy {
        wait_ms: u64::try_from(ORCA_RECONCILE_WAIT.as_millis()).unwrap_or(u64::MAX),
    }
}

pub(super) fn require_reconcile_not_working(
    registry: &Path,
    recipient: &Member,
    session: &str,
) -> Result<String> {
    let event = journal::latest_native_event(registry, &recipient.context.instance, session)?
        .ok_or(
            "Antigravity Orca state is unknown (no native Hook event); refusing reconciliation",
        )?;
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
    Ok("hook-idle".into())
}

pub(super) fn is_receiver_working(registry: &Path, recipient: &Member) -> bool {
    recipient.native_session.as_deref().is_some_and(|session| {
        crate::message::antigravity::hook_working(registry, &recipient.context.instance, session)
    })
}

pub(super) fn trigger_antigravity(
    binding: &Binding,
    recipient: &Member,
    ticket: &str,
    transport_impl: &impl Transport,
) -> std::result::Result<(), TriggerFailure> {
    let args = send_args(
        &recipient.handle,
        ticket,
        binding.config.orca_environment(),
        true,
        None,
    );
    let reply = deliver(&binding.config, &args, transport_impl).map_err(classify_trigger_error)?;
    verify_prompt_acceptance(&recipient.handle, &reply).map_err(TriggerFailure::Ambiguous)
}

fn classify_trigger_error(error: Box<dyn std::error::Error>) -> TriggerFailure {
    if error.is::<NotStarted>()
        || error.is::<crate::transport::SpawnError>()
        || pre_submit_error_kind(error.as_ref()).is_some()
    {
        TriggerFailure::PreWrite(error)
    } else {
        TriggerFailure::Ambiguous(error)
    }
}

pub(super) fn deliver_deferred_prompt(
    record: &Record,
    prompt: &str,
    runner: &impl Runner,
) -> Result<()> {
    let handle = record
        .handle
        .as_deref()
        .ok_or("missing returned Orca terminal handle")?;
    let (_, env) = record_orca_spec(record)?;
    verify_deferred_target(record, handle, env.as_deref(), runner)?;
    let wait_submit = !record.orca_is_old_host();
    let reply =
        send_deferred_with_fallback(record, handle, prompt, env.as_deref(), wait_submit, runner)?;
    verify_prompt_acceptance(handle, &reply)
}

fn send_deferred_with_fallback(
    record: &Record,
    handle: &str,
    prompt: &str,
    env: Option<&str>,
    wait_submit: bool,
    runner: &impl Runner,
) -> Result<Value> {
    let args = send_args(handle, prompt, env, wait_submit, None);
    match runner.call(record, &args) {
        Ok(reply) => Ok(reply),
        Err(error) if wait_submit && is_old_host_wait_submit_refusal(error.as_ref()) => {
            runner.call(record, &send_args(handle, prompt, env, false, None))
        }
        Err(error) => Err(error),
    }
}

fn verify_deferred_target(
    record: &Record,
    handle: &str,
    env: Option<&str>,
    runner: &impl Runner,
) -> Result<()> {
    let show = runner.call(record, &show_args(handle, env))?;
    verify_show_reply(record, &show)?;
    require_terminal_writable(terminal_object(&show)?)
}

pub(super) fn capture_endpoint_guard(team: &Team, record: &Record) -> Result<HostEndpointGuard> {
    let (_, env) = team
        .orca_spec()
        .ok_or("runtime=orca team missing host_spec")?;
    if record.orca_environment() != env {
        return Err("team Orca environment differs from launched record; refusing /compact".into());
    }
    let runtime_id = record
        .orca_runtime_id()
        .filter(|id| !id.is_empty())
        .ok_or("Orca launch record missing runtimeId; refusing /compact")?;
    Ok(HostEndpointGuard::Orca {
        environment: env.map(str::to_owned),
        runtime_id: Some(runtime_id.to_owned()),
    })
}

pub(super) fn resolve_team_endpoint(team: &Team) -> Result<HostEndpointGuard> {
    let (_, env) = team
        .orca_spec()
        .ok_or("runtime=orca team missing host_spec")?;
    let status = query_status_cli(&team.runtime_binary, env)?;
    let (runtime_id, _) = parse_status_identity(&status)?;
    Ok(HostEndpointGuard::Orca {
        environment: env.map(str::to_owned),
        runtime_id: Some(runtime_id),
    })
}

pub(super) fn verify_record_endpoint(
    record: &Record,
    guard: &HostEndpointGuard,
    label: &str,
) -> Result<()> {
    let HostEndpointGuard::Orca {
        environment,
        runtime_id,
    } = guard
    else {
        return Err(format!("{label} Orca endpoint guard mismatch").into());
    };
    if record.orca_environment() != environment.as_deref() {
        return Err(format!("{label} Orca environment changed; refusing operation").into());
    }
    let expected_rt = runtime_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            format!("{label} Orca endpoint guard missing runtimeId; refusing operation")
        })?;
    if record.orca_runtime_id() != Some(expected_rt) {
        return Err(format!("{label} Orca runtimeId changed; refusing operation").into());
    }
    Ok(())
}

pub(super) fn transport_call_limit(args: &[String]) -> Duration {
    if args.get(1).map(String::as_str) == Some("send") {
        ORCA_SEND_TIMEOUT
    } else {
        DEFAULT_ORCA_TIMEOUT
    }
}

pub(super) fn transport_call_within(
    config: &message::Config,
    args: &[String],
    limit: Duration,
) -> Result<Value> {
    run_orca_cli(&config.runtime_binary, None, args, limit)
}

pub(super) fn native_call(record: &Record, args: &[String]) -> Result<Value> {
    let limit = transport_call_limit(args);
    run_orca_cli(
        &record.config.runtime_binary,
        Some(&record.config.cwd),
        args,
        limit,
    )
}

pub(super) fn unwrap_payload(value: Value) -> Result<Value> {
    if value.get("ok").and_then(Value::as_bool) == Some(false) || value.get("error").is_some() {
        return Err(NativeFailure::decode(&value).into());
    }
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("invalid Orca CLI JSON envelope (missing ok=true)".into());
    }
    Ok(value)
}

fn run_orca_cli(
    binary: &Path,
    cwd: Option<&Path>,
    args: &[String],
    limit: Duration,
) -> Result<Value> {
    let mut cmd = Command::new(binary);
    sanitize_orca_cli(&mut cmd);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let output = transport::output_piped(cmd.args(args), limit)?;
    if !output.status.success() {
        return Err(decode_orca_failure(&output.stdout, &output.stderr).into());
    }
    let value: Value = serde_json::from_slice(&output.stdout)?;
    unwrap_payload(value)
}

fn decode_orca_failure(stdout: &[u8], stderr: &[u8]) -> NativeFailure {
    if let Ok(value) = serde_json::from_slice::<Value>(stdout)
        && value.get("error").is_some()
    {
        return NativeFailure::decode(&value);
    }
    NativeFailure::decode_stderr(stderr)
}

fn sanitize_orca_cli(cmd: &mut Command) {
    for name in crate::app::CHILD_MARKERS
        .iter()
        .copied()
        .chain(ORCA_CLI_STRIP_ENVS.iter().copied())
    {
        cmd.env_remove(name);
    }
}

/// Build the POSIX shell `--command` passed to `orca-ide terminal create`.
///
/// Isolates leaked Herdr/CrewMoor/tool-policy variables with `/usr/bin/env -u ...`
/// while preserving user authentication, PATH, proxies, and Orca's own pane hooks.
pub fn build_launch_command(record: &Record) -> Result<String> {
    let cwd = quote_shell_word(
        record
            .config
            .cwd
            .to_str()
            .ok_or("cwd must be valid UTF-8 for Orca launch")?,
    )?;
    let env_argv = build_isolated_argv(record);
    let mut quoted = Vec::with_capacity(env_argv.len());
    for word in &env_argv {
        quoted.push(quote_shell_word(word)?);
    }
    Ok(format!("cd {cwd} && exec {}", quoted.join(" ")))
}

fn build_isolated_argv(record: &Record) -> Vec<String> {
    let mut argv = vec![crate::app::ENV_PROGRAM.to_owned()];
    for key in crate::app::CHILD_MARKERS
        .iter()
        .copied()
        .chain(ORCA_EXTRA_STRIP_ENVS.iter().copied())
    {
        argv.extend(["-u".into(), key.into()]);
    }
    argv.push("--".into());
    push_injected_env(record, &mut argv);
    push_agent_argv(record, &mut argv);
    argv
}

fn push_injected_env(record: &Record, argv: &mut Vec<String>) {
    if let Some(instance) = &record.config.feedback_instance {
        argv.push(format!("{}={instance}", crate::feedback::INSTANCE_ENV));
    }
    if let Some(guard) = &record.config.tool_guard {
        for (key, value) in guard.environment() {
            argv.push(format!("{key}={value}"));
        }
    }
    if let Some(value) = &record.config.auto_compact_override {
        argv.push(format!(
            "{}={value}",
            crate::config::ANTIGRAVITY_AUTO_COMPACT_OVERRIDE_ENV
        ));
    }
    if record.config.agent == AgentKind::OpenCode {
        argv.push(format!(
            "{}={}",
            crate::opencode::prepare::LAUNCH_ENV,
            crate::opencode::prepare::launch_file(record).display()
        ));
    }
}

fn push_agent_argv(record: &Record, argv: &mut Vec<String>) {
    if record.config.agent == AgentKind::OpenCode {
        argv.push(
            crate::opencode::prepare::alias(record)
                .display()
                .to_string(),
        );
        argv.extend(crate::opencode::prepare::arguments(&record.config));
        return;
    }
    argv.extend(record.config.argv());
}

fn quote_shell_word(word: &str) -> Result<String> {
    if word.contains('\0') {
        return Err("Orca launch argument cannot contain NUL byte".into());
    }
    Ok(format!("'{}'", word.replace('\'', "'\\''")))
}

fn status_args(environment: Option<&str>) -> Vec<String> {
    let mut args = vec!["status".into()];
    push_environment(&mut args, environment);
    args.push("--json".into());
    args
}

fn create_args(
    worktree: &str,
    environment: Option<&str>,
    title: &str,
    command: &str,
) -> Vec<String> {
    let mut args = vec![
        "terminal".into(),
        "create".into(),
        "--worktree".into(),
        worktree.into(),
        "--title".into(),
        title.into(),
        "--command".into(),
        command.into(),
    ];
    push_environment(&mut args, environment);
    args.push("--json".into());
    args
}

fn show_args(handle: &str, environment: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "terminal".into(),
        "show".into(),
        "--terminal".into(),
        handle.into(),
    ];
    push_environment(&mut args, environment);
    args.push("--json".into());
    args
}

fn close_args(handle: &str, environment: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "terminal".into(),
        "close".into(),
        "--terminal".into(),
        handle.into(),
    ];
    push_environment(&mut args, environment);
    args.push("--json".into());
    args
}

fn push_environment(args: &mut Vec<String>, environment: Option<&str>) {
    if let Some(env) = environment {
        args.extend(["--environment".into(), env.into()]);
    }
}

fn record_orca_spec(record: &Record) -> Result<(String, Option<String>)> {
    let (worktree, env) = record
        .config
        .orca_spec()
        .ok_or("runtime=orca record missing host_spec")?;
    Ok((worktree.to_owned(), env.map(str::to_owned)))
}

fn require_runtime_ready(status: &Value) -> Result<()> {
    let reachable = status
        .pointer("/result/runtime/reachable")
        .and_then(Value::as_bool);
    let state = status
        .pointer("/result/runtime/state")
        .and_then(Value::as_str);
    if reachable != Some(true) || state != Some("ready") {
        return Err("Orca runtime is not reachable or ready".into());
    }
    Ok(())
}

fn parse_status_identity(status: &Value) -> Result<(String, bool)> {
    require_runtime_ready(status)?;
    let runtime_id = status
        .pointer("/result/runtime/runtimeId")
        .or_else(|| status.pointer("/_meta/runtimeId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("missing runtimeId in Orca status response")?
        .to_owned();
    let old_host = status_indicates_old_host(status);
    Ok((runtime_id, old_host))
}

fn status_indicates_old_host(status: &Value) -> bool {
    !status
        .pointer("/result/runtime/capabilities")
        .and_then(Value::as_array)
        .is_some_and(|caps| {
            caps.iter()
                .any(|c| c.as_str() == Some(PROMPT_DELIVERY_CAPABILITY))
        })
}

fn meta_runtime_id(value: &Value) -> Option<String> {
    value
        .pointer("/_meta/runtimeId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn verify_recorded_runtime_id(record: &Record, actual: &str) -> Result<()> {
    if let Some(expected) = record.orca_runtime_id()
        && expected != actual
    {
        return Err("Orca runtimeId changed since connect".into());
    }
    Ok(())
}

fn terminal_object(reply: &Value) -> Result<&Value> {
    reply
        .pointer("/result/terminal")
        .filter(|v| v.is_object())
        .ok_or_else(|| "missing result.terminal in Orca terminal show reply".into())
}

fn verify_show_reply(record: &Record, reply: &Value) -> Result<()> {
    if let Some(actual_rt) = meta_runtime_id(reply) {
        verify_recorded_runtime_id(record, &actual_rt)?;
    }
    let terminal = terminal_object(reply)?;
    let expected_handle = record
        .handle
        .as_deref()
        .ok_or("missing recorded Orca terminal handle")?;
    if text(terminal, "/handle")? != expected_handle {
        return Err("Orca terminal handle changed".into());
    }
    verify_orca_record_identity(record, terminal)
}

fn verify_orca_record_identity(record: &Record, terminal: &Value) -> Result<()> {
    let HostRecordState::Orca {
        incarnation_id,
        worktree_id,
        pty_id,
        execution_host_id,
        ..
    } = &record.host_state
    else {
        return Err("record host_state does not match runtime=orca".into());
    };
    check_opt_field(terminal, "incarnationId", incarnation_id.as_deref())?;
    check_opt_field(terminal, "worktreeId", worktree_id.as_deref())?;
    check_opt_field(terminal, "ptyId", pty_id.as_deref())?;
    check_opt_field(terminal, "executionHostId", execution_host_id.as_deref())
}

fn is_terminal_live(terminal: &Value) -> bool {
    let connected = terminal.get("connected").and_then(Value::as_bool);
    let orphaned = terminal.get("orphaned").and_then(Value::as_bool);
    let has_exit = terminal.get("exitCause").is_some_and(|v| !v.is_null());
    connected == Some(true) && orphaned != Some(true) && !has_exit
}

fn require_terminal_writable(terminal: &Value) -> Result<()> {
    if !is_terminal_live(terminal)
        || terminal.get("writable").and_then(Value::as_bool) != Some(true)
    {
        return Err("Orca terminal is closed, orphaned, or not writable".into());
    }
    Ok(())
}

fn is_missing_terminal_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<NativeFailure>().is_some_and(|e| {
        matches!(
            e.code.as_str(),
            "terminal_handle_stale" | "terminal_not_found" | "not_found"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn capabilities_declare_hook_only_and_downgrade_old_host() {
        for agent in [
            AgentKind::Codex,
            AgentKind::Claude,
            AgentKind::OpenCode,
            AgentKind::Antigravity,
        ] {
            let modern = capabilities(&agent);
            assert_eq!(modern.idle_gate, IdleGate::HookOnly);
            assert_eq!(modern.endpoint_identity, EndpointIdentity::RuntimeHandle);
            assert_eq!(modern.tool_policy_host, ToolPolicyHost::FailClosed);
            let expected_idemp = if agent == AgentKind::OpenCode {
                IntakeIdempotency::AtMostOnce
            } else {
                IntakeIdempotency::ReceiverDedup
            };
            assert_eq!(modern.intake_idempotency, expected_idemp);
            assert!(!modern.has_delivery_hold_window);
            assert!(!modern.supports_native_working_report);
            assert_eq!(
                modern.supports_interactive_compact,
                agent != AgentKind::OpenCode
            );

            let legacy = capabilities_for_provider(&agent, Some("old-host"));
            assert_eq!(legacy.intake_idempotency, IntakeIdempotency::AtMostOnce);
            assert_eq!(legacy.idle_gate, IdleGate::HookOnly);
        }
        assert_eq!(
            capabilities(&AgentKind::Antigravity).session_integrity,
            SessionIntegrity::PreInvocationAtomic
        );
        assert_eq!(
            capabilities(&AgentKind::Antigravity).context_meter,
            ContextMeter::NativeStepTokens
        );
        assert_eq!(
            capabilities(&AgentKind::Codex).session_integrity,
            SessionIntegrity::PreSubmitCheck
        );
        assert_eq!(
            capabilities(&AgentKind::Codex).context_meter,
            ContextMeter::Unknown
        );
    }

    #[test]
    fn old_host_detection_retry_args_and_error_classification_work() {
        assert!(is_old_host_send_reply(&json!({
            "result": {"send": {"prompt": {"provider": "old-host"}}}
        })));
        assert!(is_old_host_send_reply(&json!({
            "result": {"send": {"provider": "old-host"}}
        })));
        assert!(!is_old_host_send_reply(&json!({
            "result": {"send": {"prompt": {"provider": "codex"}}}
        })));

        let id = "ab7d78fc-a577-40d8-b6cd-73049456fb5f";
        let args = retry_prompt_args("term_1", "hi", Some("remote-a"), id).unwrap();
        assert!(args.windows(2).any(|w| w == ["--retry-request", id]));
        assert!(args.windows(2).any(|w| w == ["--environment", "remote-a"]));
        assert!(retry_prompt_args("term_1", "hi", None, "not-a-uuid").is_err());

        assert_eq!(
            prompt_request_id(&json!({"result": {"send": {"prompt": {"requestId": id}}}})),
            Some(id)
        );
        assert_eq!(
            prompt_request_id(&json!({"result": {"mutation": {"requestId": id}}})),
            Some(id)
        );

        let blocked = NativeFailure {
            code: "agent_prompt_blocked".into(),
            message: "trust menu".into(),
        };
        assert_eq!(pre_submit_error_kind(&blocked), Some("agent_blocked"));
        let stale = NativeFailure {
            code: "terminal_handle_stale".into(),
            message: "gone".into(),
        };
        assert_eq!(
            pre_submit_error_kind(&stale),
            Some("rejected_before_submit")
        );
        let unknown = NativeFailure {
            code: "transport_timeout".into(),
            message: "timed out".into(),
        };
        assert_eq!(pre_submit_error_kind(&unknown), None);
    }

    #[test]
    fn strip_wait_submit_and_quote_shell_word_handle_edge_cases() {
        let args = send_args("term_1", "hello", Some("env-1"), true, None);
        let stripped = strip_wait_submit(&args).unwrap();
        assert!(!stripped.iter().any(|a| a == "--wait-submit"));
        assert!(stripped.windows(2).any(|w| w == ["--environment", "env-1"]));
        assert!(strip_wait_submit(&stripped).is_none());

        assert_eq!(quote_shell_word("a'b").unwrap(), "'a'\\''b'");
        assert!(quote_shell_word("bad\0word").is_err());
        assert!(validate_selector("", "worktree", 64).is_err());
        assert!(validate_selector("-flag", "worktree", 64).is_err());
        assert!(validate_selector("path:/tmp/ok", "worktree", 64).is_ok());

        verify_bound_prompt_reply(&json!({"result": {"send": {"accepted": true}}})).unwrap();
        assert!(
            verify_bound_prompt_reply(&json!({"result": {"send": {"accepted": false}}})).is_err()
        );
        assert!(compact_args(CapsCompactAdmission::DenyNoIdleGate, "term_1").is_err());
        assert!(
            verify_close_reply(
                "term_1",
                &json!({"result": {"close": {"handle": "term_2", "ptyKilled": true}}})
            )
            .is_err()
        );
        assert!(
            verify_close_reply(
                "term_1",
                &json!({"result": {"close": {"handle": "term_1", "ptyKilled": false}}})
            )
            .is_err()
        );
        assert!(
            unwrap_payload(json!({"ok": false, "error": {"code": "bad", "message": "err"}}))
                .is_err()
        );
        assert!(unwrap_payload(json!({"result": {}})).is_err());
        let dec_stdout = decode_orca_failure(
            br#"{"error":{"code":"agent_prompt_blocked","message":"menu"}}"#,
            b"",
        );
        assert_eq!(dec_stdout.code, "agent_prompt_blocked");
        let dec_stderr = decode_orca_failure(b"not json", b"stderr text");
        assert_eq!(dec_stderr.message, "stderr text");
        assert_eq!(
            transport_call_limit(&["terminal".into(), "send".into()]),
            ORCA_SEND_TIMEOUT
        );
        assert_eq!(
            transport_call_limit(&["status".into()]),
            DEFAULT_ORCA_TIMEOUT
        );
        assert!(is_old_host_wait_submit_refusal(&NativeFailure {
            code: "old_host".into(),
            message: "old".into(),
        }));
        assert!(!is_old_host_wait_submit_refusal(&NativeFailure {
            code: "other".into(),
            message: "other".into(),
        }));
        assert_eq!(
            resolve_create_runtime_id(&json!({"_meta": {"runtimeId": "rt-1"}}), "rt-1".into())
                .unwrap(),
            "rt-1"
        );
        assert!(
            resolve_create_runtime_id(&json!({"_meta": {"runtimeId": "rt-2"}}), "rt-1".into())
                .is_err()
        );
        assert!(reject_reserved_team_name("binding").is_err());
        assert!(reject_reserved_team_name("orca-alpha").is_ok());
    }
}
