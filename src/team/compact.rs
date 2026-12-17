//! Controlled `/compact` submission for an idle team role through official container APIs.
use super::{Team, bind, context, launch_root, load};
use crate::{
    Result,
    config::{AgentKind, Runtime},
    feedback::{self, journal::Event},
    message::{
        Config, Member, NotStarted, Peer, SUBMISSION_UNCONFIRMED, Transport, antigravity, binding,
        core, tui,
    },
    native::strings,
    record::Record,
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

const COMPACT_COMMAND: &str = "/compact";

struct Target {
    config: Config,
    socket_device: u64,
    socket_inode: u64,
    member: Member,
    session: String,
    agent: AgentKind,
    snapshot: Value,
}

/// Trigger native `/compact` on an idle owned role without human pane switching.
pub fn compact(dir: &Path, role: &str, transport: &impl Transport) -> Result<Value> {
    let team = load(dir)?;
    let target = prepare_target(&team, dir, role, transport)?;
    require_native_idle(&team, &target)?;
    let native_turn = submit_compact(&target, transport)?;
    Ok(receipt_json(&team, role, &target, native_turn))
}

fn prepare_target(
    team: &Team,
    dir: &Path,
    role: &str,
    transport: &impl Transport,
) -> Result<Target> {
    let spec = team.role(role)?;
    require_supported(&spec.agent)?;
    let target = capture_target(team, dir, role, &spec.agent, transport)?;
    verify_launched_live(dir, role, &target.member)?;
    Ok(target)
}

fn require_supported(agent: &AgentKind) -> Result<()> {
    match agent {
        AgentKind::Antigravity | AgentKind::Claude | AgentKind::Codex => Ok(()),
        AgentKind::OpenCode => Err(
            "team compact does not support opencode; no interactive terminal /compact protocol is verified"
                .into(),
        ),
    }
}

fn capture_target(
    team: &Team,
    dir: &Path,
    role: &str,
    agent: &AgentKind,
    transport: &impl Transport,
) -> Result<Target> {
    let peer = bind::peer(dir, role)?;
    let (config, socket_device, socket_inode) = build_config(team, dir, &peer)?;
    let (member, session, snapshot) = resolve_member(team, dir, role, &config, &peer, transport)?;
    socket_guard(&config.socket, socket_device, socket_inode)?;
    Ok(Target {
        config,
        socket_device,
        socket_inode,
        member,
        session,
        agent: agent.clone(),
        snapshot,
    })
}

fn resolve_member(
    team: &Team,
    dir: &Path,
    role: &str,
    config: &Config,
    peer: &Peer,
    transport: &impl Transport,
) -> Result<(Member, String, Value)> {
    core::instance(config, transport)?;
    let (context, session) = capture_session(team, dir, role)?;
    let snapshot = binding::get(config, &peer.handle, transport)?;
    let member = capture_member(config, context, &session, peer, &snapshot, transport)?;
    Ok((member, session, snapshot))
}

fn build_config(team: &Team, dir: &Path, peer: &Peer) -> Result<(Config, u64, u64)> {
    let (socket, core_id, core_version) = bind::endpoint(team)?;
    let socket = socket.canonicalize()?;
    let metadata = fs::metadata(&socket)?;
    let config = Config {
        runtime: team.runtime.clone(),
        core_id,
        core_version,
        runtime_binary: team.runtime_binary.clone(),
        socket,
        feedback_registry: team.feedback_registry.clone(),
        team_config: Some(dir.join("team.json")),
        worker_constraint: None,
        dispatcher: peer.clone(),
        worker: peer.clone(),
    };
    Ok((config, metadata.dev(), metadata.ino()))
}

fn capture_session(team: &Team, dir: &Path, role: &str) -> Result<(feedback::Context, String)> {
    let context = context(dir, role)?;
    let session = feedback::registered_session(&team.feedback_registry, &context)?
        .ok_or("native session not registered yet; role state is unknown, refusing /compact")?;
    feedback::require_unchanged(&team.feedback_registry, &context)?;
    Ok((context, session))
}

fn capture_member(
    config: &Config,
    context: feedback::Context,
    session: &str,
    peer: &Peer,
    snapshot: &Value,
    transport: &impl Transport,
) -> Result<Member> {
    if config.runtime == Runtime::Core {
        let mut member = core::capture(context, peer, snapshot, None)?;
        member.native_session = Some(session.into());
        return Ok(member);
    }
    tui::capture(
        config,
        context,
        session.into(),
        peer,
        snapshot,
        None,
        transport,
    )
}

fn verify_launched_live(dir: &Path, role: &str, member: &Member) -> Result<()> {
    let record = Record::load(&launch_root(dir, role))?;
    if record.phase.is_stopped() {
        return Err("role is already stopped; refusing /compact".into());
    }
    bind::launched(dir, member)
}

fn require_native_idle(team: &Team, target: &Target) -> Result<()> {
    require_container_not_busy(&target.config.runtime, &target.snapshot)?;
    let event = feedback::journal::latest_native_event(
        &team.feedback_registry,
        &target.member.context.instance,
        &target.session,
    )?
    .ok_or("agent state is unknown (no native Hook event recorded); refusing /compact")?;
    require_stop_event(&target.agent, &event)?;
    if target.agent == AgentKind::Antigravity {
        require_antigravity_idle(team, target, event.received_ms)?;
    }
    Ok(())
}

fn require_container_not_busy(runtime: &Runtime, snapshot: &Value) -> Result<()> {
    let busy = match runtime {
        Runtime::Core => {
            snapshot["reported"] == true
                && matches!(
                    snapshot["status"]["state"].as_str(),
                    Some("working" | "blocked")
                )
        }
        Runtime::Tui => {
            snapshot["screen_detection_skipped"] == true
                && matches!(
                    snapshot["agent_status"].as_str(),
                    Some("working" | "blocked")
                )
        }
    };
    if busy {
        return Err(
            "native container status reports agent is busy or blocked; refusing /compact".into(),
        );
    }
    Ok(())
}

fn require_stop_event(agent: &AgentKind, event: &Event) -> Result<()> {
    if event.event != "Stop" {
        return Err(format!(
            "agent is not known to be idle (latest native event is {}); refusing /compact",
            event.event
        )
        .into());
    }
    if *agent == AgentKind::Antigravity {
        return require_antigravity_stop_idle(event);
    }
    Ok(())
}

fn require_antigravity_stop_idle(event: &Event) -> Result<()> {
    match event.native.get("fully_idle").and_then(Value::as_bool) {
        Some(true) => Ok(()),
        Some(false) => Err(
            "antigravity native Stop reports fullyIdle=false (working); refusing /compact".into(),
        ),
        None => Err(
            "antigravity native Stop missing fullyIdle (state unknown); refusing /compact".into(),
        ),
    }
}

fn require_antigravity_idle(team: &Team, target: &Target, stop_ms: u64) -> Result<()> {
    let instance = &target.member.context.instance;
    if antigravity::has_active_invocation(
        &team.feedback_registry,
        instance,
        &target.session,
        stop_ms,
    )? {
        return Err(
            "antigravity role is working (PreInvocation newer than latest Stop); refusing /compact"
                .into(),
        );
    }
    if antigravity::has_pending_tickets(&team.feedback_registry, instance)? {
        return Err("antigravity role has unclaimed pending ticket(s); refusing /compact".into());
    }
    Ok(())
}

fn submit_compact(target: &Target, transport: &impl Transport) -> Result<Option<u64>> {
    socket_guard(
        &target.config.socket,
        target.socket_device,
        target.socket_inode,
    )?;
    let args = match target.config.runtime {
        Runtime::Tui => strings(&["agent", "prompt", &target.member.handle, COMPACT_COMMAND]),
        Runtime::Core => strings(&["send", &target.member.handle, COMPACT_COMMAND]),
    };
    let result = transport.call(&target.config, &args);
    confirm_submission(target, result, transport)
}

fn confirm_submission(
    target: &Target,
    result: Result<Value>,
    transport: &impl Transport,
) -> Result<Option<u64>> {
    let result = match result {
        Err(error) if error.is::<NotStarted>() => return Err(error),
        result => result,
    };
    result
        .and_then(|value| verify_submission(target, &value, transport))
        .map_err(|error| {
            format!(
                "{SUBMISSION_UNCONFIRMED}: {error}; outcome may be unknown; do not automatically resend"
            )
            .into()
        })
}

fn verify_submission(
    target: &Target,
    value: &Value,
    transport: &impl Transport,
) -> Result<Option<u64>> {
    let turn = verify_acceptance(target, value)?;
    recheck_target(target, transport)?;
    Ok(turn)
}

fn verify_acceptance(target: &Target, value: &Value) -> Result<Option<u64>> {
    if target.config.runtime == Runtime::Core {
        let turn = value["turn"]
            .as_u64()
            .ok_or("missing core /compact acceptance turn")?;
        return Ok(Some(turn));
    }
    if value["type"] != "agent_prompted" {
        return Err("missing native /compact prompt acceptance".into());
    }
    verify_tui_member(&target.member, &value["agent"])?;
    Ok(None)
}

fn recheck_target(target: &Target, transport: &impl Transport) -> Result<()> {
    socket_guard(
        &target.config.socket,
        target.socket_device,
        target.socket_inode,
    )?;
    core::instance(&target.config, transport)?;
    feedback::require_unchanged(&target.config.feedback_registry, &target.member.context)?;
    let snapshot = binding::get(&target.config, &target.member.handle, transport)?;
    verify_member_snapshot(&target.config, &target.member, &snapshot, transport)
}

fn verify_member_snapshot(
    config: &Config,
    member: &Member,
    snapshot: &Value,
    transport: &impl Transport,
) -> Result<()> {
    if config.runtime == Runtime::Core {
        return core::verify(member, snapshot);
    }
    verify_tui_member(member, snapshot)?;
    tui::check_process(config, member, transport)
}

fn verify_tui_member(member: &Member, value: &Value) -> Result<()> {
    if member.terminal_id.is_none() || member.workspace_id.is_none() {
        return Err("missing bound TUI location".into());
    }
    tui::session_matches(member, value)?;
    if !tui_location_matches(member, value) {
        return Err("bound Agent location changed".into());
    }
    Ok(())
}

fn tui_location_matches(member: &Member, value: &Value) -> bool {
    value["pane_id"].as_str() == Some(member.handle.as_str())
        && value["terminal_id"].as_str() == member.terminal_id.as_deref()
        && value["workspace_id"].as_str() == member.workspace_id.as_deref()
}

fn socket_guard(socket: &Path, device: u64, inode: u64) -> Result<()> {
    let metadata = fs::metadata(socket)?;
    if (metadata.dev(), metadata.ino()) != (device, inode) {
        return Err("container socket instance changed; refusing /compact".into());
    }
    Ok(())
}

fn receipt_json(team: &Team, role: &str, target: &Target, native_turn: Option<u64>) -> Value {
    let mut doc = json!({
        "team": team.team,
        "role": role,
        "agent": target.agent,
        "runtime": team.runtime,
        "handle": target.member.handle,
        "native_session": target.session,
        "command": COMPACT_COMMAND,
        "transport": "accepted",
        "note": "native submission accepted; does not prove compaction completed"
    });
    if let Some(turn) = native_turn {
        doc["native_turn"] = json!(turn);
    }
    doc
}
