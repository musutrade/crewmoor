//! Existing local core only. No CLI autostart and no semantic Agent state.
use super::{Binding, Config, Member, Peer, Transport};
use crate::{
    Result,
    feedback::Context,
    native::{pid, strings, text},
    process,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub created_ms: u64,
    pub argv: Vec<String>,
    pub process: process::Identity,
}
pub fn instance(config: &Config, transport: &impl Transport) -> Result<()> {
    let status = transport.call(config, &strings(&["server", "status"]))?;
    if status["core"]["id"].as_str() != config.core_id() {
        return Err("configured core instance changed".into());
    }
    if status["version"].as_str() != config.core_version() {
        return Err("configured core version changed".into());
    }
    Ok(())
}
pub fn capture(
    context: Context,
    peer: &Peer,
    value: &Value,
    launcher: Option<&process::Identity>,
) -> Result<Member> {
    if text(value, "/address")? != peer.handle {
        return Err("use the exact local core address".into());
    }
    let identity = capture_process(&context, peer, value, launcher)?;
    let member = Member {
        context,
        handle: peer.handle.clone(),
        native_session: None,
        opencode: None,
        host_member: crate::host::spec::HostMemberState::HerdrCore {
            core: Some(identity),
        },
    };
    verify(&member, value)?;
    Ok(member)
}
fn capture_process(
    context: &Context,
    peer: &Peer,
    value: &Value,
    launcher: Option<&process::Identity>,
) -> Result<Identity> {
    let executable = peer
        .agent_executable
        .as_deref()
        .ok_or("missing core Agent executable")?;
    let identity = Identity {
        created_ms: value["created_ms"]
            .as_u64()
            .ok_or("missing terminal generation")?,
        argv: serde_json::from_value(value["argv"].clone())?,
        process: located(context, peer, value, launcher, executable)?,
    };
    if launcher.is_none() {
        check_argv(&identity, peer, executable)?;
    }
    Ok(identity)
}
/// OpenCode: the API-recorded launcher. Others: the image launched by the team.
fn located(
    context: &Context,
    peer: &Peer,
    value: &Value,
    launcher: Option<&process::Identity>,
    executable: &std::path::Path,
) -> Result<process::Identity> {
    let pid = pid(value, "/pid")?;
    let cwd = &context.registration.cwd;
    let Some(expected) = launcher else {
        return process::agent_identity(
            pid,
            process::Expected::pick(peer.image(), executable),
            cwd,
        );
    };
    if expected.pid != pid {
        return Err("OpenCode terminal is not its API-recorded launch".into());
    }
    process::verify_cwd_as("opencode-launcher", expected, cwd)
        .map_err(|e| format!("OpenCode terminal is not its API-recorded launch: {e}"))?;
    Ok(expected.clone())
}
/// The terminal argv must be exactly what the team launched; never re-resolved on disk.
fn check_argv(identity: &Identity, peer: &Peer, executable: &std::path::Path) -> Result<()> {
    if let Some(launched) = peer.argv() {
        if identity.argv != launched {
            return Err("core terminal argv differs from the launched argv".into());
        }
        return Ok(());
    }
    legacy_argv(identity, executable)
}
/// Configurations saved before #78 carry no launch argv: keep the original disk check.
fn legacy_argv(identity: &Identity, executable: &std::path::Path) -> Result<()> {
    let prefix = crate::app::child_prefix(true);
    let argv = match identity.argv.strip_prefix(prefix.as_slice()) {
        Some(argv) => crate::tool_policy::agent_arguments(argv)?,
        None => &identity.argv,
    };
    let first = argv.first().ok_or("missing Agent launch argv")?;
    if std::path::Path::new(first).canonicalize()? != executable.canonicalize()? {
        return Err("core launch executable differs".into());
    }
    Ok(())
}
pub fn verify(member: &Member, value: &Value) -> Result<()> {
    let identity = member
        .core_identity()
        .ok_or("missing bound core terminal identity")?;
    verify_location(member, identity, value)?;
    if value["argv"] != serde_json::to_value(&identity.argv)? {
        return Err("core terminal launch argv changed".into());
    }
    let subject = format!("bound({}) Agent", member.context.registration.role);
    process::verify_cwd_as(
        &subject,
        &identity.process,
        &member.context.registration.cwd,
    )
}
fn verify_location(member: &Member, identity: &Identity, value: &Value) -> Result<()> {
    if value["address"].as_str() != Some(&member.handle)
        || value["created_ms"].as_u64() != Some(identity.created_ms)
        || value["pid"].as_u64() != Some(u64::from(identity.process.pid))
        || !crate::core::same_cwd(value["cwd"].as_str(), &member.context.registration.cwd)
    {
        return Err("core terminal generation/process/location changed".into());
    }
    Ok(())
}
/// Confirm delivery after `terminal.send` has returned.
///
/// The pre-send gate in `route()` (mod.rs) already verified both dispatcher and worker.
/// This is a conservative post-send check: if either session changed in the narrow window
/// between send and here, the result is `SUBMISSION_UNCONFIRMED` — the message was
/// physically delivered but its receipt cannot be certified.
pub fn submitted(
    binding: &Binding,
    value: &Value,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<u64> {
    let turn = value["turn"]
        .as_u64()
        .ok_or("missing core send acceptance turn")?;
    binding.guard()?;
    instance(&binding.config, transport)?;
    recheck_submitted_members(binding, is_halt, transport)?;
    binding.guard()?;
    Ok(turn)
}

fn recheck_submitted_members(
    binding: &Binding,
    is_halt: bool,
    transport: &impl Transport,
) -> Result<()> {
    if binding.remote.is_some() {
        return binding.check(binding.local_member(), transport);
    }
    binding.check(&binding.dispatcher, transport)?;
    if !is_halt {
        binding.check(&binding.worker, transport)?;
    }
    Ok(())
}
pub(crate) fn antigravity_trigger(
    binding: &Binding,
    recipient: &Member,
    ticket: &str,
    transport: &impl Transport,
) -> std::result::Result<(), super::antigravity::TriggerFailure> {
    let args = prepare_antigravity_send(binding, recipient, ticket, transport)
        .map_err(super::antigravity::TriggerFailure::PreWrite)?;
    let receipt = transport
        .call(&binding.config, &args)
        .map_err(classify_core_send_error)?;
    if receipt["turn"].as_u64().is_none() {
        return Err(super::antigravity::TriggerFailure::Ambiguous(
            "missing core ticket submission receipt".into(),
        ));
    }
    Ok(())
}
fn prepare_antigravity_send(
    binding: &Binding,
    recipient: &Member,
    ticket: &str,
    transport: &impl Transport,
) -> Result<Vec<String>> {
    let value = transport.call(&binding.config, &strings(&["get", &recipient.handle]))?;
    binding.verify(recipient, &value)?;
    let args = antigravity_input(&value, &recipient.handle, ticket)?;
    binding.guard()?;
    Ok(args)
}
fn classify_core_send_error(
    error: Box<dyn std::error::Error>,
) -> super::antigravity::TriggerFailure {
    if error.is::<super::NotStarted>() || super::core_pre_submit_kind(error.as_ref()).is_some() {
        super::antigravity::TriggerFailure::PreWrite(error)
    } else {
        super::antigravity::TriggerFailure::Ambiguous(error)
    }
}
fn antigravity_input(value: &Value, terminal: &str, ticket: &str) -> Result<Vec<String>> {
    if value["reported"] == true {
        match value["status"]["state"].as_str() {
            Some(state @ ("idle" | "working")) => {
                return Ok(strings(&["send", terminal, ticket, "--if", state]));
            }
            // hc 0.1.17 cannot condition on done. Its native blocked check still applies.
            Some("done") => return Ok(strings(&["send", terminal, ticket])),
            _ => {}
        }
    }
    Err(
        "Antigravity has not reported idle, working or done on this core terminal; ticket not submitted"
            .into(),
    )
}
pub fn call(config: &Config, args: &[String], limit: std::time::Duration) -> Result<Value> {
    let (method, params) = request(args)?;
    crate::app::exchange_within(&config.socket, method, params, limit)
}
fn request(args: &[String]) -> Result<(&'static str, Value)> {
    match args {
        [server, status] if server == "server" && status == "status" => {
            Ok(("server.status", json!({})))
        }
        _ => terminal_request(args),
    }
}
fn terminal_request(args: &[String]) -> Result<(&'static str, Value)> {
    match args {
        [get, terminal] if get == "get" => {
            crate::app::component(terminal)?;
            Ok(("terminal.get", json!({"terminal":terminal})))
        }
        [send, terminal, text] if send == "send" => send_request(terminal, text, None),
        [send, terminal, text, gate, state] if send == "send" && gate == "--if" => {
            send_request(terminal, text, Some(state))
        }
        _ => Err("core messages permit only existing local status/get/send".into()),
    }
}
fn send_request(terminal: &str, text: &str, state: Option<&str>) -> Result<(&'static str, Value)> {
    crate::app::component(terminal)?;
    let mut params = json!({"terminal":terminal,"text":text,"force":false,"wait":false});
    if let Some(state) = state {
        params["if"] = json!(state);
    }
    Ok(("terminal.send", params))
}
