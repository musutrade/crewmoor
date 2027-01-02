//! Herdr Core / App host adapter implementation (`HostAdapter::HerdrCore`).
//!
//! Consolidates `herdr-core` `draft_wait` timeout/reconcile config parsing, App layout
//! validation, OSC 7501 status inspection, and `hc` RPC dispatch.

use super::{
    HostMessageEndpoint, HostReconcilePolicy,
    spec::{HostConfig, HostMessageConfig, HostTeamConfig},
};
use crate::{
    Result, app, app_target,
    config::{AgentKind, Config, Runtime},
    decisions::capability_matrix::{
        CapabilityMatrix, CapsCompactAdmission, ContextMeter, EndpointIdentity, IdleGate,
        IntakeIdempotency, SessionIntegrity, ToolPolicyHost,
    },
    feedback::{Context, model},
    message::{self, Binding, Member, Peer, Transport, antigravity::TriggerFailure},
    native::{Native, Runner, identity_from, strings, text},
    process,
    record::Record,
    team::{Role, Team},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Explicit override (milliseconds) for `Native` `herdr-core` `terminal.send` RPC read timeout.
pub const CORE_SEND_TIMEOUT_ENV: &str = "CREWMOOR_CORE_SEND_TIMEOUT_MS";
const DEFAULT_NATIVE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_HERDR_CORE_DRAFT_WAIT: Duration = Duration::from_secs(60);
const CORE_SEND_MARGIN: Duration = Duration::from_secs(15);
const CORE_RECONCILE_QUIET_MARGIN: Duration = Duration::from_secs(5);
const MAX_HERDR_CORE_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

/// Pre-submit error raised when an existing `herdr-core/config.toml` cannot be safely read
/// or parsed and no explicit `CREWMOOR_CORE_SEND_TIMEOUT_MS` override was supplied.
#[derive(Debug)]
pub struct CoreTimeoutConfigError(String);
impl std::fmt::Display for CoreTimeoutConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for CoreTimeoutConfigError {}

#[derive(Deserialize)]
struct HerdrCoreConfig {
    draft_wait: Option<toml::Value>,
}

#[derive(Clone, Copy)]
enum ConfigPurpose {
    Send,
    Reconcile,
}

/// Read timeout for `Native` `herdr-core` `terminal.send` calls.
pub fn core_send_timeout() -> Result<Duration> {
    let raw = std::env::var(CORE_SEND_TIMEOUT_ENV).ok();
    let config = herdr_core_config_path();
    resolve_core_send_timeout(raw.as_deref(), config.as_deref())
}

/// Minimum age a core Antigravity `.pending` ticket must reach before orphan reconciliation
/// may assume any `herdr-core` `draft_wait` hold has elapsed (`>= 65s`).
pub(crate) fn core_reconcile_wait() -> Result<Duration> {
    reconcile_wait_for_config(herdr_core_config_path().as_deref())
}

pub(crate) fn resolve_core_send_timeout(
    raw_env: Option<&str>,
    config_path: Option<&Path>,
) -> Result<Duration> {
    if let Some(override_timeout) = parse_timeout_env(raw_env) {
        return Ok(override_timeout);
    }
    let draft_wait = read_herdr_core_draft_wait(config_path, ConfigPurpose::Send)?;
    Ok(draft_wait
        .max(DEFAULT_HERDR_CORE_DRAFT_WAIT)
        .saturating_add(CORE_SEND_MARGIN))
}

fn reconcile_wait_for_config(config_path: Option<&Path>) -> Result<Duration> {
    let draft_wait = read_herdr_core_draft_wait(config_path, ConfigPurpose::Reconcile)?;
    Ok(draft_wait
        .max(DEFAULT_HERDR_CORE_DRAFT_WAIT)
        .saturating_add(CORE_RECONCILE_QUIET_MARGIN))
}

fn parse_timeout_env(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

fn herdr_core_config_path() -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    herdr_core_config_path_from(xdg.as_deref(), home.as_deref())
}

fn herdr_core_config_path_from(
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(dir) = xdg.map(Path::new).filter(|p| p.is_absolute()) {
        return Some(dir.join("herdr-core/config.toml"));
    }
    let home = home.map(Path::new).filter(|p| p.is_absolute())?;
    Some(home.join(".config/herdr-core/config.toml"))
}

fn config_error(path: &Path, detail: &str, purpose: ConfigPurpose) -> Box<dyn std::error::Error> {
    match purpose {
        ConfigPurpose::Send => Box::new(CoreTimeoutConfigError(format!(
            "herdr-core config {} {detail}; fix the config or set {CORE_SEND_TIMEOUT_ENV} explicitly",
            path.display()
        ))),
        ConfigPurpose::Reconcile => format!(
            "herdr-core config {} {detail}; reconcile requires a readable, valid herdr-core/config.toml to confirm the draft_wait window",
            path.display()
        )
        .into(),
    }
}

fn read_herdr_core_draft_wait(path: Option<&Path>, purpose: ConfigPurpose) -> Result<Duration> {
    let Some(path) = path else {
        return Ok(DEFAULT_HERDR_CORE_DRAFT_WAIT);
    };
    let Some(text) = read_regular_config_text(path, purpose)? else {
        return Ok(DEFAULT_HERDR_CORE_DRAFT_WAIT);
    };
    parse_draft_wait_toml(&text).map_err(|detail| config_error(path, &detail, purpose))
}

fn read_regular_config_text(path: &Path, purpose: ConfigPurpose) -> Result<Option<String>> {
    match fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(config_error(
            path,
            &format!("unreadable ({error})"),
            purpose,
        )),
        Ok(meta) => read_existing_config_text(path, &meta, purpose).map(Some),
    }
}

fn read_existing_config_text(
    path: &Path,
    meta: &fs::Metadata,
    purpose: ConfigPurpose,
) -> Result<String> {
    if !meta.is_file() {
        return Err(config_error(path, "is not a regular file", purpose));
    }
    let file =
        fs::File::open(path).map_err(|error| config_error(path, &error.to_string(), purpose))?;
    let bytes = crate::fs_util::read_bounded(file, MAX_HERDR_CORE_CONFIG_BYTES, "herdr-core")
        .map_err(|error| config_error(path, &error.to_string(), purpose))?;
    String::from_utf8(bytes).map_err(|error| config_error(path, &error.to_string(), purpose))
}

fn parse_draft_wait_toml(text: &str) -> std::result::Result<Duration, String> {
    let parsed: HerdrCoreConfig =
        toml::from_str(text).map_err(|error| format!("invalid TOML ({error})"))?;
    let Some(value) = parsed.draft_wait.as_ref() else {
        return Ok(DEFAULT_HERDR_CORE_DRAFT_WAIT);
    };
    parse_draft_wait_value(value)
}

fn parse_draft_wait_value(value: &toml::Value) -> std::result::Result<Duration, String> {
    match value {
        toml::Value::Integer(secs) => Ok(Duration::from_secs(u64::try_from(*secs).unwrap_or(0))),
        toml::Value::Float(secs) => parse_draft_wait_float(*secs),
        _ => Err("has invalid non-numeric draft_wait".into()),
    }
}

fn parse_draft_wait_float(secs: f64) -> std::result::Result<Duration, String> {
    if !secs.is_finite() {
        return Err("has non-finite draft_wait".into());
    }
    if secs <= 0.0 {
        return Ok(Duration::ZERO);
    }
    Duration::try_from_secs_f64(secs).map_err(|_| "has out-of-range draft_wait".into())
}

pub(super) fn capabilities(agent: &AgentKind) -> CapabilityMatrix {
    let session_integrity = if *agent == AgentKind::Antigravity {
        SessionIntegrity::PreInvocationAtomic
    } else {
        SessionIntegrity::PreSubmitCheck
    };
    let supports_compact = *agent != AgentKind::OpenCode;
    let idle_gate = if supports_compact {
        IdleGate::NativeIfIdle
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
        has_delivery_hold_window: true,
        supports_native_working_report: true,
        supports_interactive_compact: supports_compact,
    }
}

pub(super) fn validate_config(config: &Config) -> Result<()> {
    if let Some(app) = config.core_app() {
        app.validate(&config.runtime)?;
    }
    Ok(())
}

pub(super) fn validate_auto_compact_env() -> Result<()> {
    app::check_env_program()
}

pub(super) fn config_extra_argv(config: &Config, native_args: &[String]) -> Vec<String> {
    if config.agent == AgentKind::Codex && !native_args.iter().any(|a| a == "--no-daemon") {
        return vec!["--no-daemon".into()];
    }
    Vec::new()
}

pub(super) fn validate_team(team: &Team) -> Result<()> {
    if let Some(path) = team.core_app_target() {
        crate::config::absolute(path)?;
    }
    Ok(())
}

pub(super) fn check_team_placement(
    team: &Team,
    layout: &mut impl FnMut(&app::Binding) -> Result<Value>,
) -> Result<()> {
    let target = team.app()?;
    let mut apps = Vec::new();
    for role in &team.roles {
        apps.push(
            team.role_app_from(&target, role)?
                .unwrap_or_else(|| target.clone()),
        );
    }
    if target.space_id.is_none() {
        return Ok(());
    }
    let doc = layout(&target)?;
    for app in &apps {
        app::existing_layout(app, &doc)?;
    }
    Ok(())
}

pub(super) fn build_role_host_config(
    team: &Team,
    role: &Role,
    shared_project: Option<crate::project::Project>,
) -> Result<Option<HostConfig>> {
    let app = team.role_app(role)?;
    let app_target = app
        .is_none()
        .then(|| team.core_app_target().cloned())
        .flatten();
    Ok(Some(HostConfig::HerdrCore {
        app,
        app_target,
        team_project: shared_project,
    }))
}

pub(super) fn shared_project(
    team: &Team,
    record: &Record,
) -> Result<Option<crate::project::Project>> {
    if team.app()?.space_id.is_some() {
        return Ok(None);
    }
    let project = record
        .core_project()
        .cloned()
        .ok_or("dispatcher project unknown")?;
    Ok(Some(project))
}

pub(super) fn spawn(record: &mut Record, runner: &impl Runner) -> Result<()> {
    crate::core::create(record, runner)
}

pub(super) fn inspect(record: &mut Record, runner: &impl Runner) -> Result<()> {
    let value = crate::core::inspect_target(record, runner)?;
    crate::core::observe(record, value)
}

pub(super) fn guard_record(record: &Record) -> Result<()> {
    if record.server_owned != record.config.core_app().is_none() {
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
    crate::core::stop(record, runner)
}

pub(super) fn record_socket(record: &Record) -> PathBuf {
    if let Some(app) = record.config.core_app() {
        return app.socket.clone();
    }
    record
        .config
        .endpoint_dir
        .as_ref()
        .map(|dir| dir.join(format!("{}.sock", record.session)))
        .unwrap_or_else(|| record.root.join("runtime.sock"))
}

pub(super) fn message_endpoint(team: &Team) -> Result<HostMessageEndpoint> {
    let app = team.app()?;
    let version = team
        .runtime_version
        .strip_prefix("hc ")
        .unwrap_or(&team.runtime_version);
    Ok(HostMessageEndpoint {
        socket: app.socket,
        host_spec: Some(HostMessageConfig::HerdrCore {
            core_id: Some(app.core_id),
            core_version: Some(version.into()),
        }),
    })
}

pub(super) fn peer_launch_argv(record: &Record) -> Option<Vec<String>> {
    Some(crate::core::launch_argv(record))
}

pub(super) fn same_launched_resource(record: &Record, member: &Member) -> bool {
    let Some(core) = member.core_identity() else {
        return false;
    };
    record.created_ms == Some(core.created_ms)
        && record.handle.as_deref() == Some(member.handle.as_str())
        && record
            .agent_process
            .as_ref()
            .is_none_or(|p| p.same_process(&core.process))
}

pub(super) fn validate_message_config(config: &message::Config) -> Result<()> {
    crate::config::absolute(&config.socket)?;
    validate_core_host_spec(config)?;
    validate_core_peers(config)
}

fn validate_core_host_spec(config: &message::Config) -> Result<()> {
    if let Some(spec) = &config.host_spec
        && !spec.matches_runtime(&config.runtime)
    {
        return Err("message config host_spec does not match runtime=core".into());
    }
    model::identifier(config.core_version().ok_or("core_version required")?)?;
    app::component(config.core_id().ok_or("core_id required")?)
}

fn validate_core_peers(config: &message::Config) -> Result<()> {
    for peer in [&config.dispatcher, &config.worker] {
        peer.validate_core()?;
    }
    Ok(())
}

pub(super) fn verify_instance(
    config: &message::Config,
    transport_impl: &impl Transport,
) -> Result<()> {
    crate::message::core::instance(config, transport_impl)
}

pub(super) fn bind_member(
    context: Context,
    session: String,
    peer: &Peer,
    snapshot: &Value,
    opencode: Option<crate::opencode::binding::Bound>,
) -> Result<Member> {
    let mut member = crate::message::core::capture(
        context,
        peer,
        snapshot,
        opencode.as_ref().map(|e| &e.launcher),
    )?;
    member.native_session = Some(session);
    member.opencode = opencode;
    Ok(member)
}

pub(super) fn verify_member(member: &Member, snapshot: &Value) -> Result<()> {
    crate::message::core::verify(member, snapshot)
}

pub(super) fn get_member_snapshot(
    config: &message::Config,
    handle: &str,
    transport_impl: &impl Transport,
) -> Result<Value> {
    transport_impl.call(config, &strings(&["get", handle]))
}

pub(super) fn prompt_args(handle: &str, text: &str) -> Vec<String> {
    strings(&["send", handle, text])
}

pub(super) fn verify_bound_prompt_reply(reply: &Value) -> Result<()> {
    reply["turn"]
        .as_u64()
        .ok_or("missing core deferred Codex initial prompt turn")?;
    Ok(())
}

pub(super) fn is_container_busy(snapshot: &Value) -> bool {
    snapshot["reported"] == true
        && matches!(
            snapshot["status"]["state"].as_str(),
            Some("working" | "blocked")
        )
}

pub(super) fn compact_args(admission: CapsCompactAdmission, handle: &str) -> Result<Vec<String>> {
    match admission {
        CapsCompactAdmission::AllowNativeIfIdle => {
            Ok(strings(&["send", handle, "/compact", "--if", "idle"]))
        }
        CapsCompactAdmission::AllowHookVerified => Ok(strings(&["send", handle, "/compact"])),
        _ => Err("native container does not report idle or done; refusing /compact".into()),
    }
}

pub(super) fn verify_compact_acceptance(value: &Value) -> Result<Option<u64>> {
    let turn = value["turn"]
        .as_u64()
        .ok_or("missing core /compact acceptance turn")?;
    Ok(Some(turn))
}

pub(super) fn reconcile_policy() -> Result<HostReconcilePolicy> {
    let wait = core_reconcile_wait()?;
    Ok(HostReconcilePolicy {
        wait_ms: u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
    })
}

pub(super) fn require_reconcile_not_working(snapshot: &Value) -> Result<String> {
    if snapshot["state"] != "live" {
        return Err("bound Antigravity core terminal is not live; refusing reconciliation".into());
    }
    if snapshot["reported"] != true {
        return Err(
            "bound Antigravity core terminal has no native status report; refusing reconciliation"
                .into(),
        );
    }
    require_core_reported_state(snapshot["status"]["state"].as_str())
}

fn require_core_reported_state(state: Option<&str>) -> Result<String> {
    match state {
        Some(idle @ ("idle" | "done")) => Ok(idle.into()),
        Some("working") => {
            Err("bound Antigravity core terminal reports working; refusing reconciliation".into())
        }
        Some("blocked") => {
            Err("bound Antigravity core terminal reports blocked; refusing reconciliation".into())
        }
        _ => {
            Err("bound Antigravity core terminal state is unknown; refusing reconciliation".into())
        }
    }
}

pub(super) fn is_receiver_working(snapshot: &Value) -> bool {
    snapshot["reported"] == true && snapshot["status"]["state"] == "working"
}

pub(super) fn trigger_antigravity(
    binding: &Binding,
    recipient: &Member,
    ticket: &str,
    transport_impl: &impl Transport,
) -> std::result::Result<(), TriggerFailure> {
    crate::message::core::antigravity_trigger(binding, recipient, ticket, transport_impl)
}

pub(super) fn native_command(record: &Record, cmd: &mut Command) {
    cmd.env("HC_SESSION", &record.session)
        .env("HC_SOCKET", record.socket());
    cmd.arg("--json");
}

pub(super) fn boot_native(record: &Record) -> Result<process::Identity> {
    Native.call(record, &strings(&["server", "start"]))?;
    identity_from(&Native.call(record, &strings(&["server", "status"]))?)
}

pub(super) fn transport_call_limit(args: &[String]) -> Result<Duration> {
    if args.first().map(String::as_str) == Some("send") {
        return core_send_timeout();
    }
    Ok(DEFAULT_NATIVE_TIMEOUT)
}

pub(super) fn transport_call_within(
    config: &message::Config,
    args: &[String],
    limit: Duration,
) -> Result<Value> {
    crate::message::core::call(config, args, limit)
}

pub(super) fn discover_team(
    target: &Path,
    client: &str,
) -> Result<(HostTeamConfig, String, Value)> {
    let app = app::Binding::load(target, &Runtime::Core)?;
    let (status, doc) = app_target::discover(&app.socket)?;
    let server = core_version(&app, &status, client)?;
    app::check_host_processes(&identity_from(&status)?, &status)?;
    if app.space_id.is_some() {
        app::existing_layout(&app, &doc)?;
    }
    Ok((
        HostTeamConfig::HerdrCore {
            app_target: Some(target.to_path_buf()),
        },
        server,
        doc,
    ))
}

fn core_version(app: &app::Binding, status: &Value, client: &str) -> Result<String> {
    if text(status, "/core/id")? != app.core_id {
        return Err("existing app_target core identity is stale; regenerate it explicitly".into());
    }
    let server = text(status, "/version")?;
    model::identifier(&server)?;
    if client.strip_prefix("hc ") != Some(server.as_str()) {
        return Err(
            "core client/server versions differ; current team start/bind requires equal versions"
                .into(),
        );
    }
    Ok(server)
}

pub(super) fn deliver_deferred_prompt(
    record: &Record,
    prompt: &str,
    runner: &impl Runner,
) -> Result<()> {
    crate::team::prompt::deliver_core(
        record,
        prompt,
        runner,
        &mut crate::team::prompt::core_send_native,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn core_send_timeout_scales_with_draft_wait_and_honors_env_override() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.toml");
        assert_eq!(
            resolve_core_send_timeout(None, Some(&missing)).unwrap(),
            Duration::from_secs(75)
        );
        assert_eq!(
            reconcile_wait_for_config(Some(&missing)).unwrap(),
            Duration::from_secs(65)
        );
        assert_eq!(
            reconcile_wait_for_config(None).unwrap(),
            Duration::from_secs(65)
        );

        let cfg = dir.path().join("config.toml");
        fs::write(&cfg, "draft_wait = 7200\nnotes = false\n").unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)).unwrap(),
            Duration::from_secs(7215)
        );
        assert_eq!(
            reconcile_wait_for_config(Some(&cfg)).unwrap(),
            Duration::from_secs(7205)
        );

        let mut commented = "# comment line padding\n".repeat(4000);
        commented.push_str("draft_wait = 120\n");
        assert!(commented.len() > 64 * 1024);
        fs::write(&cfg, commented).unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)).unwrap(),
            Duration::from_secs(135)
        );
        assert_eq!(
            reconcile_wait_for_config(Some(&cfg)).unwrap(),
            Duration::from_secs(125)
        );

        fs::write(&cfg, "notes = false\n").unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)).unwrap(),
            Duration::from_secs(75)
        );

        fs::write(&cfg, "draft_wait = 5.5\n").unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)).unwrap(),
            Duration::from_secs(75)
        );
        assert_eq!(
            resolve_core_send_timeout(Some("250"), Some(&cfg)).unwrap(),
            Duration::from_millis(250)
        );
        assert_eq!(
            resolve_core_send_timeout(Some("0"), Some(&cfg)).unwrap(),
            Duration::from_secs(75)
        );
        assert_eq!(
            resolve_core_send_timeout(Some("invalid"), Some(&cfg)).unwrap(),
            Duration::from_secs(75)
        );
    }

    #[test]
    fn draft_wait_parser_handles_edge_values_and_fails_closed_on_bad_config() {
        assert_eq!(
            parse_draft_wait_toml("draft_wait = -5").unwrap(),
            Duration::ZERO
        );
        assert_eq!(
            parse_draft_wait_toml("draft_wait = -1.5").unwrap(),
            Duration::ZERO
        );
        assert_eq!(
            parse_draft_wait_toml("draft_wait = 7200").unwrap(),
            Duration::from_secs(7200)
        );
        assert_eq!(
            parse_draft_wait_toml("draft_wait = 12.5").unwrap(),
            Duration::from_millis(12_500)
        );
        assert!(parse_draft_wait_toml("draft_wait = 1e30").is_err());
        assert!(parse_draft_wait_toml("draft_wait = nan").is_err());
        assert!(parse_draft_wait_toml("draft_wait = \"60\"").is_err());
        assert!(parse_draft_wait_toml("not toml = [").is_err());
        assert_eq!(
            herdr_core_config_path_from(Some(OsStr::new("/xdg")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/xdg/herdr-core/config.toml"))
        );
        assert_eq!(
            herdr_core_config_path_from(Some(OsStr::new("relative")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/herdr-core/config.toml"))
        );
        assert_eq!(herdr_core_config_path_from(None, None), None);
        let rec_dir_err = reconcile_wait_for_config(Some(Path::new("/tmp")))
            .unwrap_err()
            .to_string();
        assert!(
            !rec_dir_err.contains(CORE_SEND_TIMEOUT_ENV),
            "{rec_dir_err}"
        );
        assert!(
            rec_dir_err.contains("reconcile requires a readable, valid herdr-core/config.toml"),
            "{rec_dir_err}"
        );
        let dir_err = resolve_core_send_timeout(None, Some(Path::new("/tmp"))).unwrap_err();
        assert!(dir_err.is::<CoreTimeoutConfigError>(), "{dir_err}");
        assert!(dir_err.to_string().contains(CORE_SEND_TIMEOUT_ENV));
        let dir = tempfile::tempdir().unwrap();
        let huge = dir.path().join("huge.toml");
        fs::write(
            &huge,
            vec![b'#'; (MAX_HERDR_CORE_CONFIG_BYTES + 16) as usize],
        )
        .unwrap();
        let rec_huge_err = reconcile_wait_for_config(Some(&huge))
            .unwrap_err()
            .to_string();
        assert!(
            !rec_huge_err.contains(CORE_SEND_TIMEOUT_ENV),
            "{rec_huge_err}"
        );
        assert!(
            rec_huge_err.contains("reconcile requires a readable, valid herdr-core/config.toml"),
            "{rec_huge_err}"
        );
        let huge_err = resolve_core_send_timeout(None, Some(&huge)).unwrap_err();
        assert!(huge_err.is::<CoreTimeoutConfigError>(), "{huge_err}");
        assert!(huge_err.to_string().contains(CORE_SEND_TIMEOUT_ENV));
        assert_eq!(
            resolve_core_send_timeout(Some("900"), Some(&huge)).unwrap(),
            Duration::from_millis(900)
        );
        let bad = dir.path().join("bad.toml");
        fs::write(&bad, "draft_wait = \"bad\"\n").unwrap();
        let rec_bad_err = reconcile_wait_for_config(Some(&bad))
            .unwrap_err()
            .to_string();
        assert!(
            !rec_bad_err.contains(CORE_SEND_TIMEOUT_ENV),
            "{rec_bad_err}"
        );
        assert!(
            rec_bad_err.contains("reconcile requires a readable, valid herdr-core/config.toml"),
            "{rec_bad_err}"
        );
        let bad_err = resolve_core_send_timeout(None, Some(&bad)).unwrap_err();
        assert!(bad_err.is::<CoreTimeoutConfigError>(), "{bad_err}");
        assert!(bad_err.to_string().contains(CORE_SEND_TIMEOUT_ENV));
    }
}
