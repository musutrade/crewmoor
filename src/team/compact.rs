//! Controlled `/compact` submission for an idle team role through official container APIs.
use super::{Role, Team, bind, context, launch_root, load};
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
    record: Record,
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
    team.role(role)?;
    let root = super::role_dir(dir, role);
    let _lock = if root.is_dir() {
        Some(crate::record::Lock::take(&root)?)
    } else {
        None
    };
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
    let record = load_live_record(dir, role)?;
    let context = context(dir, role)?;
    verify_role_consistency(team, spec, &record, &context)?;
    let target = capture_target(team, dir, role, record, context, transport)?;
    bind::launched(dir, &target.member)?;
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

fn load_live_record(dir: &Path, role: &str) -> Result<Record> {
    let record = Record::load(&launch_root(dir, role))?;
    if record.phase.is_stopped() {
        return Err("role is already stopped; refusing /compact".into());
    }
    record.guard()?;
    Ok(record)
}

fn verify_role_consistency(
    team: &Team,
    spec: &Role,
    record: &Record,
    context: &feedback::Context,
) -> Result<()> {
    verify_record_matches(team, spec, record, context)?;
    verify_registered_context(team, spec, context)
}

fn verify_record_matches(
    team: &Team,
    spec: &Role,
    record: &Record,
    context: &feedback::Context,
) -> Result<()> {
    let actual = (
        record.config.team.as_str(),
        record.config.role.as_str(),
        &record.config.runtime,
        &record.config.agent,
        record.config.feedback_instance.as_deref(),
        record.config.feedback_registry.as_deref(),
    );
    let expected = (
        team.team.as_str(),
        spec.role.as_str(),
        &team.runtime,
        &spec.agent,
        Some(context.instance.as_str()),
        Some(team.feedback_registry.as_path()),
    );
    if actual != expected {
        return Err(
            "launch record disagrees with team configuration or role context; refusing /compact"
                .into(),
        );
    }
    Ok(())
}

fn verify_registered_context(team: &Team, spec: &Role, context: &feedback::Context) -> Result<()> {
    let registered = feedback::model::load(&team.feedback_registry, &context.instance)?;
    let actual = (
        &registered,
        context.registration.team.as_str(),
        context.registration.role.as_str(),
        &context.registration.agent,
    );
    let expected = (context, team.team.as_str(), spec.role.as_str(), &spec.agent);
    if actual != expected {
        return Err(
            "role context disagrees with feedback registration or team configuration; refusing /compact"
                .into(),
        );
    }
    Ok(())
}

fn capture_target(
    team: &Team,
    dir: &Path,
    role: &str,
    record: Record,
    context: feedback::Context,
    transport: &impl Transport,
) -> Result<Target> {
    let peer = bind::peer(dir, role)?;
    let (config, socket_device, socket_inode) = build_config(team, dir, &record, &peer)?;
    let agent = record.config.agent.clone();
    let (member, session, snapshot) = resolve_member(team, context, &config, &peer, transport)?;
    record.guard()?;
    socket_guard(&config.socket, socket_device, socket_inode)?;
    Ok(Target {
        record,
        config,
        socket_device,
        socket_inode,
        member,
        session,
        agent,
        snapshot,
    })
}

fn resolve_member(
    team: &Team,
    context: feedback::Context,
    config: &Config,
    peer: &Peer,
    transport: &impl Transport,
) -> Result<(Member, String, Value)> {
    core::instance(config, transport)?;
    let session = capture_session(team, &context)?;
    let snapshot = binding::get(config, &peer.handle, transport)?;
    let member = capture_member(config, context, &session, peer, &snapshot, transport)?;
    verify_session_still_unchanged(&config.feedback_registry, &member.context, &session)?;
    Ok((member, session, snapshot))
}

fn build_config(
    team: &Team,
    dir: &Path,
    record: &Record,
    peer: &Peer,
) -> Result<(Config, u64, u64)> {
    let (socket, core_id, core_version) = bind::endpoint(team)?;
    let socket = socket.canonicalize()?;
    if socket != record.socket().canonicalize()? {
        return Err("team endpoint socket differs from launched record; refusing /compact".into());
    }
    let metadata = fs::metadata(&socket)?;
    if Some(metadata.ino()) != record.socket_inode {
        return Err("container socket instance changed; refusing /compact".into());
    }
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

fn capture_session(team: &Team, context: &feedback::Context) -> Result<String> {
    let session = feedback::registered_session(&team.feedback_registry, context)?
        .ok_or("native session not registered yet; role state is unknown, refusing /compact")?;
    feedback::require_unchanged(&team.feedback_registry, context)?;
    Ok(session)
}

fn verify_session_still_unchanged(
    registry: &Path,
    context: &feedback::Context,
    expected: &str,
) -> Result<()> {
    feedback::require_unchanged(registry, context)?;
    let actual = feedback::registered_session(registry, context)?;
    if actual.as_deref() != Some(expected) {
        return Err("native session changed during /compact check; refusing /compact".into());
    }
    Ok(())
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
    if is_container_busy(runtime, snapshot) {
        return Err(
            "native container status reports agent is busy or blocked; refusing /compact".into(),
        );
    }
    Ok(())
}

fn is_container_busy(runtime: &Runtime, snapshot: &Value) -> bool {
    match runtime {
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
    }
}

fn require_stop_event(agent: &AgentKind, event: &Event) -> Result<()> {
    if event.event != "Stop" {
        return Err(format!(
            "agent is not known to be idle (latest native event is {}); refusing /compact",
            event.event
        )
        .into());
    }
    match agent {
        AgentKind::Antigravity => require_antigravity_stop_idle(event),
        AgentKind::Claude => require_claude_stop_idle(event),
        _ => Ok(()),
    }
}

fn require_claude_stop_idle(event: &Event) -> Result<()> {
    let count = event
        .native
        .get("background_tasks_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if count > 0 {
        return Err(format!(
            "claude native Stop reports {count} running background task(s); refusing /compact"
        )
        .into());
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
    if antigravity::has_pending_tickets(&team.feedback_registry, instance)? {
        return Err("antigravity role has unclaimed pending ticket(s); refusing /compact".into());
    }
    if antigravity::has_active_invocation(
        &team.feedback_registry,
        instance,
        &target.session,
        stop_ms,
    )? {
        return Err(
            "antigravity role is not idle (PreInvocation newer than latest Stop or different conversation); refusing /compact"
                .into(),
        );
    }
    Ok(())
}

fn submit_compact(target: &Target, transport: &impl Transport) -> Result<Option<u64>> {
    guard_ownership(target)?;
    verify_session_still_unchanged(
        &target.config.feedback_registry,
        &target.member.context,
        &target.session,
    )?;
    let args = compact_args(target)?;
    let result = transport.call(&target.config, &args);
    confirm_submission(target, result, transport)
}

fn core_reports_idle(snapshot: &Value) -> bool {
    snapshot["reported"] == true && snapshot["status"]["state"].as_str() == Some("idle")
}

fn core_reports_done(snapshot: &Value) -> bool {
    snapshot["reported"] == true && snapshot["status"]["state"].as_str() == Some("done")
}

fn compact_args(target: &Target) -> Result<Vec<String>> {
    use crate::decisions::lifecycle::CompactAdmissionFacts;
    let facts = CompactAdmissionFacts {
        runtime: target.config.runtime.as_decision(),
        agent: target.agent.as_decision(),
        container_busy: is_container_busy(&target.config.runtime, &target.snapshot),
        hook_reports_idle: true,
        core_reported: target.snapshot["reported"] == true,
        core_reports_idle: core_reports_idle(&target.snapshot),
        core_reports_done: core_reports_done(&target.snapshot),
    };
    let admission = crate::authority::runtime::decide_compact_admission(facts)?;
    compact_args_for_admission(admission, &target.member.handle)
}

fn compact_args_for_admission(
    admission: crate::decisions::lifecycle::CompactAdmission,
    handle: &str,
) -> Result<Vec<String>> {
    use crate::decisions::lifecycle::CompactAdmission;
    match admission {
        CompactAdmission::AllowTuiPrompt => {
            Ok(strings(&["agent", "prompt", handle, COMPACT_COMMAND]))
        }
        CompactAdmission::AllowCoreSendIfIdle => {
            Ok(strings(&["send", handle, COMPACT_COMMAND, "--if", "idle"]))
        }
        CompactAdmission::AllowCoreSendHookVerified => {
            Ok(strings(&["send", handle, COMPACT_COMMAND]))
        }
        _ => Err("native container does not report idle or done; refusing /compact".into()),
    }
}

fn classify_compact_error_kind(
    error: &(dyn std::error::Error + 'static),
) -> crate::decisions::lifecycle::CompactErrorKind {
    use crate::decisions::lifecycle::CompactErrorKind;
    if error.is::<NotStarted>() {
        return CompactErrorKind::NotStarted;
    }
    if error.is::<crate::transport::SpawnError>() {
        return CompactErrorKind::SpawnError;
    }
    if error.is::<crate::message::CoreTimeoutConfigError>() {
        return CompactErrorKind::CoreTimeoutConfigError;
    }
    classify_compact_native_or_post(error)
}

fn classify_compact_native_or_post(
    error: &(dyn std::error::Error + 'static),
) -> crate::decisions::lifecycle::CompactErrorKind {
    use crate::decisions::lifecycle::CompactErrorKind;
    if error.is::<crate::app::PostWriteError>() {
        return CompactErrorKind::PostWriteError;
    }
    let Some(native) = error.downcast_ref::<crate::failure::NativeFailure>() else {
        return CompactErrorKind::OtherTransportError;
    };
    match native.code.as_str() {
        "status_mismatch" | "state_mismatch" => CompactErrorKind::StateMismatch,
        "blocked" | "agent_blocked" => CompactErrorKind::Blocked,
        "terminal_not_found" => CompactErrorKind::TerminalNotFound,
        _ => CompactErrorKind::OtherTransportError,
    }
}

fn confirm_submission(
    target: &Target,
    result: Result<Value>,
    transport: &impl Transport,
) -> Result<Option<u64>> {
    use crate::decisions::lifecycle::CompactFailureClass;
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            let kind = classify_compact_error_kind(error.as_ref());
            if crate::authority::runtime::classify_compact_failure(kind)?
                == CompactFailureClass::PreWriteRefused
            {
                return Err(error);
            }
            return Err(format_compact_unconfirmed(error));
        }
    };
    verify_submission(target, &value, transport).map_err(format_compact_unconfirmed)
}

fn format_compact_unconfirmed(error: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
    format!(
        "{SUBMISSION_UNCONFIRMED}: {error}; outcome may be unknown; do not automatically resend"
    )
    .into()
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
    guard_ownership(target)?;
    core::instance(&target.config, transport)?;
    verify_session_still_unchanged(
        &target.config.feedback_registry,
        &target.member.context,
        &target.session,
    )?;
    let snapshot = binding::get(&target.config, &target.member.handle, transport)?;
    verify_member_snapshot(&target.config, &target.member, &snapshot, transport)?;
    verify_session_still_unchanged(
        &target.config.feedback_registry,
        &target.member.context,
        &target.session,
    )?;
    guard_ownership(target)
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

fn guard_ownership(target: &Target) -> Result<()> {
    target.record.guard()?;
    socket_guard(
        &target.config.socket,
        target.socket_device,
        target.socket_inode,
    )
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
