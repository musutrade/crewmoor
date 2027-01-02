//! TUI identity: the Hook-registered session is authoritative, the pane's Agent
//! process locates it, and Herdr's optional `agent_session` is an extra check.
use super::{Config, Member, Peer, Transport};
use crate::{
    Result,
    feedback::Context,
    native::{pid, strings, text},
    process,
};
use serde_json::Value;

pub fn capture(
    config: &Config,
    context: Context,
    session: String,
    peer: &Peer,
    agent: &Value,
    launcher: Option<&process::Identity>,
    transport: &impl Transport,
) -> Result<Member> {
    let handle = text(agent, "/pane_id")?;
    if peer.handle != handle {
        return Err("use the exact returned pane handle".into());
    }
    // A new binding always locates the Agent process; only saved bindings may lack it.
    let process = Some(capture_process(
        config, &context, &handle, peer, launcher, transport,
    )?);
    let member = Member {
        context,
        handle,
        native_session: Some(session),
        opencode: None,
        host_member: crate::host::spec::HostMemberState::HerdrTui {
            terminal_id: Some(text(agent, "/terminal_id")?),
            workspace_id: Some(text(agent, "/workspace_id")?),
            process,
        },
    };
    session_matches(&member, agent)?;
    Ok(member)
}
fn capture_process(
    config: &Config,
    context: &Context,
    handle: &str,
    peer: &Peer,
    launcher: Option<&process::Identity>,
    transport: &impl Transport,
) -> Result<process::Identity> {
    let pid = locate(config, context, handle, transport)?;
    let subject = subject(context);
    // OpenCode: the API-recorded launcher process. Others: the image launched by the team.
    if let Some(expected) = launcher {
        if expected.pid != pid {
            return Err("OpenCode pane is not its API-recorded launcher".into());
        }
        process::verify_cwd_as(&subject, expected, &context.registration.cwd)
            .map_err(|e| format!("OpenCode pane is not its API-recorded launcher: {e}"))?;
        return Ok(expected.clone());
    }
    let executable = peer
        .agent_executable
        .as_deref()
        .ok_or("TUI binding needs the Agent executable for process location")?;
    process::agent_identity(
        pid,
        process::Expected::pick(peer.image(), executable),
        &context.registration.cwd,
    )
}
/// Agent kind must match; a container session, when present, must equal the registered one.
pub fn session_matches(member: &Member, value: &Value) -> Result<()> {
    let registration = &member.context.registration;
    if text(value, "/agent")? != registration.agent.executable_name() {
        return Err("bound Agent kind changed".into());
    }
    // OpenCode uses its session API. Antigravity checks the active session in PreInvocation.
    if matches!(
        registration.agent,
        crate::config::AgentKind::OpenCode | crate::config::AgentKind::Antigravity
    ) {
        return Ok(());
    }
    let container = value.get("agent_session").filter(|v| !v.is_null());
    let Some(container) = container else {
        return member
            .tui_process()
            .map(|_| ())
            .ok_or_else(|| "no container session and no bound Agent process identity".into());
    };
    let expected = member
        .native_session
        .as_deref()
        .or(registration.native_session_id.as_deref())
        .ok_or("binding has no registered native session")?;
    if text(container, "/kind")? != "id" || text(container, "/value")? != expected {
        return Err("bound Agent native session changed".into());
    }
    Ok(())
}
/// Re-observe the pane's Agent process; any replacement, re-exec or cwd change is refused.
pub fn check_process(config: &Config, member: &Member, transport: &impl Transport) -> Result<()> {
    let Some(expected) = member.tui_process() else {
        return Ok(());
    };
    let pid = locate(config, &member.context, &member.handle, transport)?;
    let subject = subject(&member.context);
    if pid != expected.pid {
        let actual = process::identity(pid)?;
        return Err(format!(
            "bound Agent process changed; refusing message: {}",
            process::mismatch(&subject, expected, &actual)
        )
        .into());
    }
    process::verify_cwd_as(&subject, expected, &member.context.registration.cwd)
        .map_err(|e| format!("bound Agent process changed; refusing message: {e}").into())
}
/// Names the bound object in refusals, e.g. `worker(release) Agent`.
fn subject(context: &Context) -> String {
    format!("bound({}) Agent", context.registration.role)
}
/// The single foreground process of this Agent kind in the exact bound pane.
fn locate(
    config: &Config,
    context: &Context,
    handle: &str,
    transport: &impl Transport,
) -> Result<u32> {
    let value = transport.call(
        config,
        &strings(&["pane", "process-info", "--pane", handle]),
    )?;
    let info = &value["process_info"];
    if info["pane_id"].as_str() != Some(handle) {
        return Err("process-info pane changed".into());
    }
    let list = info["foreground_processes"]
        .as_array()
        .ok_or("missing pane foreground processes")?;
    let kind = context.registration.agent.executable_name();
    let mut matches = list.iter().filter(|v| v["name"] == kind);
    let found = matches
        .next()
        .ok_or("bound Agent process not found in pane")?;
    if matches.next().is_some() {
        return Err("multiple matching Agent processes; location unknown".into());
    }
    pid(found, "/pid")
}
