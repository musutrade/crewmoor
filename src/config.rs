use crate::{
    Result,
    host::{HostAdapter, spec::HostConfig},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::path::PathBuf;

/// Antigravity CLI per-session auto-compaction threshold override environment variable.
pub const ANTIGRAVITY_AUTO_COMPACT_OVERRIDE_ENV: &str = "AGY_CLI_AUTO_COMPACT_OVERRIDE";

/// Current schema version for `Config`, `Team`, `Record`, and `message::Binding` (Issue #153).
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// Validates an optional `schema_version` field: omitted (`None`, legacy v1) and
/// `Some(1..=CURRENT_SCHEMA_VERSION)` are accepted; `0` or future versions fail closed.
pub fn validate_schema_version(version: Option<u32>, label: &str) -> Result<()> {
    match version {
        None | Some(1..=CURRENT_SCHEMA_VERSION) => Ok(()),
        Some(other) => Err(format!(
            "unsupported {label} schema_version {other} (supported: 1..={CURRENT_SCHEMA_VERSION})"
        )
        .into()),
    }
}

pub(crate) fn serialize_schema_version(version: Option<u32>) -> Option<u32> {
    match version {
        None | Some(1..=CURRENT_SCHEMA_VERSION) => Some(CURRENT_SCHEMA_VERSION),
        Some(other) => Some(other),
    }
}

pub(crate) fn extract_schema_version(
    value: &serde_json::Value,
    label: &str,
) -> std::result::Result<Option<u32>, String> {
    let Some(map) = value.as_object() else {
        return Err(format!("{label} must be a JSON/TOML object"));
    };
    let Some(raw) = map.get("schema_version") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let version = raw
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| format!("invalid {label} schema_version"))?;
    Ok(Some(version))
}

pub(crate) fn deserialize_versioned<'de, D, V1, V2, T>(
    deserializer: D,
    label: &str,
    from_v1: fn(V1) -> std::result::Result<T, String>,
    from_v2: fn(V2) -> std::result::Result<T, String>,
) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    V1: serde::de::DeserializeOwned,
    V2: serde::de::DeserializeOwned,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    let version = extract_schema_version(&raw, label).map_err(serde::de::Error::custom)?;
    decode_versioned_value(raw, version, label, from_v1, from_v2).map_err(serde::de::Error::custom)
}

fn decode_versioned_value<V1, V2, T>(
    raw: serde_json::Value,
    version: Option<u32>,
    label: &str,
    from_v1: fn(V1) -> std::result::Result<T, String>,
    from_v2: fn(V2) -> std::result::Result<T, String>,
) -> std::result::Result<T, String>
where
    V1: serde::de::DeserializeOwned,
    V2: serde::de::DeserializeOwned,
{
    match version {
        None | Some(1) => from_v1(serde_json::from_value(raw).map_err(|e| e.to_string())?),
        Some(CURRENT_SCHEMA_VERSION) => {
            from_v2(serde_json::from_value(raw).map_err(|e| e.to_string())?)
        }
        Some(other) => Err(format!(
            "unsupported {label} schema_version {other} (supported: 1..={CURRENT_SCHEMA_VERSION})"
        )),
    }
}

/// Role workspace write policy (`read_write` default or `read_only` for audit roles).
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    #[default]
    ReadWrite,
    ReadOnly,
}

impl WorkspaceMode {
    pub fn is_default(&self) -> bool {
        *self == Self::ReadWrite
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Tui,
    Core,
    Orca,
}
impl Runtime {
    pub fn as_decision(&self) -> Option<crate::decisions::lifecycle::RuntimeKind> {
        match self {
            Self::Tui => Some(crate::decisions::lifecycle::RuntimeKind::Tui),
            Self::Core => Some(crate::decisions::lifecycle::RuntimeKind::Core),
            Self::Orca => None,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Codex,
    Claude,
    OpenCode,
    #[serde(alias = "agy")]
    Antigravity,
}
impl AgentKind {
    pub fn as_decision(&self) -> crate::decisions::lifecycle::AgentKind {
        match self {
            Self::Codex => crate::decisions::lifecycle::AgentKind::Codex,
            Self::Claude => crate::decisions::lifecycle::AgentKind::Claude,
            Self::OpenCode => crate::decisions::lifecycle::AgentKind::OpenCode,
            Self::Antigravity => crate::decisions::lifecycle::AgentKind::Antigravity,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
        }
    }
    pub fn executable_name(&self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            _ => self.name(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub schema_version: Option<u32>,
    pub team: String,
    pub role: String,
    pub runtime: Runtime,
    pub cwd: PathBuf,
    pub store: PathBuf,
    pub endpoint_dir: Option<PathBuf>,
    pub runtime_binary: PathBuf,
    pub runtime_version: String,
    pub agent: AgentKind,
    pub agent_executable: PathBuf,
    pub agent_version: Option<String>,
    pub agent_args: Vec<String>,
    pub feedback_instance: Option<String>,
    pub initial_prompt: Option<String>,
    pub opencode: Option<crate::opencode::Options>,
    pub feedback_registry: Option<PathBuf>,
    pub tool_guard: Option<crate::tool_policy::Guard>,
    /// Role tab/pane label; defaults to `<role> · <agent>`.
    pub label: Option<String>,
    /// Explicitly pass native session-only folder trust for `cwd` (Antigravity/Codex).
    pub trust_cwd: bool,
    /// Omit Antigravity `--prompt-interactive` from launch argv so `team start` can submit
    /// `initial_prompt` once after startup settles.
    pub defer_initial_prompt: bool,
    /// Antigravity-only per-session `AGY_CLI_AUTO_COMPACT_OVERRIDE` value.
    pub auto_compact_override: Option<String>,
    /// Nested host-specific configuration (Schema v2).
    pub host_spec: Option<HostConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigV1 {
    #[serde(default)]
    schema_version: Option<u32>,
    team: String,
    role: String,
    runtime: Runtime,
    cwd: PathBuf,
    store: PathBuf,
    #[serde(default)]
    endpoint_dir: Option<PathBuf>,
    runtime_binary: PathBuf,
    runtime_version: String,
    agent: AgentKind,
    agent_executable: PathBuf,
    #[serde(default)]
    agent_version: Option<String>,
    #[serde(default)]
    agent_args: Vec<String>,
    #[serde(default)]
    app: Option<crate::app::Binding>,
    #[serde(default)]
    app_target: Option<PathBuf>,
    #[serde(default)]
    host: Option<Host>,
    #[serde(default)]
    feedback_instance: Option<String>,
    #[serde(default)]
    initial_prompt: Option<String>,
    #[serde(default)]
    opencode: Option<crate::opencode::Options>,
    #[serde(default)]
    feedback_registry: Option<PathBuf>,
    #[serde(default)]
    tool_guard: Option<crate::tool_policy::Guard>,
    #[serde(default)]
    workspace_label: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    team_workspace: Option<String>,
    #[serde(default)]
    team_project: Option<crate::project::Project>,
    #[serde(default)]
    trust_cwd: bool,
    #[serde(default)]
    defer_initial_prompt: bool,
    #[serde(default)]
    auto_compact_override: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfigV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schema_version: Option<u32>,
    team: String,
    role: String,
    runtime: Runtime,
    cwd: PathBuf,
    store: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    endpoint_dir: Option<PathBuf>,
    runtime_binary: PathBuf,
    runtime_version: String,
    agent: AgentKind,
    agent_executable: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_version: Option<String>,
    #[serde(default)]
    agent_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    feedback_instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    initial_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    feedback_registry: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    trust_cwd: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    defer_initial_prompt: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_compact_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opencode: Option<crate::opencode::Options>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_guard: Option<crate::tool_policy::Guard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_spec: Option<HostConfig>,
}

fn config_host_spec_from_v1(
    host: Option<Host>,
    workspace_label: Option<String>,
    team_workspace: Option<String>,
    app: Option<crate::app::Binding>,
    app_target: Option<PathBuf>,
    team_project: Option<crate::project::Project>,
) -> std::result::Result<Option<HostConfig>, String> {
    let has_tui = host.is_some() || workspace_label.is_some() || team_workspace.is_some();
    let has_core = app.is_some() || app_target.is_some() || team_project.is_some();
    if has_tui && has_core {
        return Err("host and app cannot both be configured".into());
    }
    if has_tui {
        return Ok(Some(HostConfig::HerdrTui {
            host,
            workspace_label,
            team_workspace,
        }));
    }
    if has_core {
        return Ok(Some(HostConfig::HerdrCore {
            app,
            app_target,
            team_project,
        }));
    }
    Ok(None)
}

fn config_from_v1(v1: ConfigV1) -> std::result::Result<Config, String> {
    if v1.runtime == Runtime::Orca {
        return Err("runtime=orca requires schema_version = 2".into());
    }
    let host_spec = config_host_spec_from_v1(
        v1.host,
        v1.workspace_label,
        v1.team_workspace,
        v1.app,
        v1.app_target,
        v1.team_project,
    )?;
    Ok(Config {
        schema_version: v1.schema_version,
        team: v1.team,
        role: v1.role,
        runtime: v1.runtime,
        cwd: v1.cwd,
        store: v1.store,
        endpoint_dir: v1.endpoint_dir,
        runtime_binary: v1.runtime_binary,
        runtime_version: v1.runtime_version,
        agent: v1.agent,
        agent_executable: v1.agent_executable,
        agent_version: v1.agent_version,
        agent_args: v1.agent_args,
        feedback_instance: v1.feedback_instance,
        initial_prompt: v1.initial_prompt,
        opencode: v1.opencode,
        feedback_registry: v1.feedback_registry,
        tool_guard: v1.tool_guard,
        label: v1.label,
        trust_cwd: v1.trust_cwd,
        defer_initial_prompt: v1.defer_initial_prompt,
        auto_compact_override: v1.auto_compact_override,
        host_spec,
    })
}

fn config_from_v2(v2: ConfigV2) -> std::result::Result<Config, String> {
    Ok(Config {
        schema_version: v2.schema_version,
        team: v2.team,
        role: v2.role,
        runtime: v2.runtime,
        cwd: v2.cwd,
        store: v2.store,
        endpoint_dir: v2.endpoint_dir,
        runtime_binary: v2.runtime_binary,
        runtime_version: v2.runtime_version,
        agent: v2.agent,
        agent_executable: v2.agent_executable,
        agent_version: v2.agent_version,
        agent_args: v2.agent_args,
        feedback_instance: v2.feedback_instance,
        initial_prompt: v2.initial_prompt,
        opencode: v2.opencode,
        feedback_registry: v2.feedback_registry,
        tool_guard: v2.tool_guard,
        label: v2.label,
        trust_cwd: v2.trust_cwd,
        defer_initial_prompt: v2.defer_initial_prompt,
        auto_compact_override: v2.auto_compact_override,
        host_spec: v2.host_spec,
    })
}

impl Serialize for Config {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let wire = ConfigV2 {
            schema_version: serialize_schema_version(self.schema_version),
            team: self.team.clone(),
            role: self.role.clone(),
            runtime: self.runtime.clone(),
            cwd: self.cwd.clone(),
            store: self.store.clone(),
            endpoint_dir: self.endpoint_dir.clone(),
            runtime_binary: self.runtime_binary.clone(),
            runtime_version: self.runtime_version.clone(),
            agent: self.agent.clone(),
            agent_executable: self.agent_executable.clone(),
            agent_version: self.agent_version.clone(),
            agent_args: self.agent_args.clone(),
            feedback_instance: self.feedback_instance.clone(),
            initial_prompt: self.initial_prompt.clone(),
            feedback_registry: self.feedback_registry.clone(),
            label: self.label.clone(),
            trust_cwd: self.trust_cwd,
            defer_initial_prompt: self.defer_initial_prompt,
            auto_compact_override: self.auto_compact_override.clone(),
            opencode: self.opencode.clone(),
            tool_guard: self.tool_guard.clone(),
            host_spec: self.host_spec.clone(),
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Config {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserialize_versioned(deserializer, "config", config_from_v1, config_from_v2)
    }
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}
/// An existing TUI server that CrewMoor connects to but never owns or stops.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub socket: PathBuf,
    pub server_version: String,
    /// Existing user workspace that receives role tabs; never renamed or closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}
/// Display labels: one readable line, never an option or control text.
pub fn label(value: &str) -> Result<()> {
    if value.trim() != value
        || value.is_empty()
        || value.chars().count() > 64
        || value.starts_with('-')
        || value.chars().any(char::is_control)
    {
        return Err(
            "label must be 1..64 characters without control, edge spaces or leading -".into(),
        );
    }
    Ok(())
}
/// Native layout ids such as Herdr `w1`; validated before they become CLI arguments.
pub fn native_id(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 64
        || value.starts_with('-')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b))
    {
        return Err("invalid native workspace id".into());
    }
    Ok(())
}
/// Team-scoped live name, valid for Herdr agents (`[a-z][a-z0-9_-]{0,31}`) and hc
/// terminals (1-32 of `a-z 0-9 - _ .`): `<team>-<role>`, else `<role>-<team hash>`.
pub fn scoped_name(team: &str, role: &str) -> String {
    let joined = format!("{team}-{role}");
    if joined.len() <= 32 && joined.starts_with(|c: char| c.is_ascii_lowercase()) {
        return joined;
    }
    format!("{role}-{}", short_hash(team))
}
/// Seven hex digits of FNV-1a 64; stable across releases and platforms.
fn short_hash(value: &str) -> String {
    let hash = value.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{:016x}", hash)[..7].into()
}
pub fn name(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 24 {
        return Err("name must have 1..24 characters".into());
    }
    if value.starts_with('-')
        || value.ends_with('-')
        || !value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(
            "name must contain lowercase letters, digits or - and not start/end with -".into(),
        );
    }
    Ok(())
}
impl Config {
    pub fn adapter(&self) -> HostAdapter {
        HostAdapter::for_runtime(&self.runtime)
    }

    pub fn tui_host(&self) -> Option<&Host> {
        self.host_spec.as_ref().and_then(HostConfig::tui_host)
    }

    pub fn tui_workspace_label(&self) -> Option<&str> {
        self.host_spec
            .as_ref()
            .and_then(HostConfig::tui_workspace_label)
    }

    pub fn tui_team_workspace(&self) -> Option<&str> {
        self.host_spec
            .as_ref()
            .and_then(HostConfig::tui_team_workspace)
    }

    pub fn core_app(&self) -> Option<&crate::app::Binding> {
        self.host_spec.as_ref().and_then(HostConfig::core_app)
    }

    pub fn core_app_mut(&mut self) -> Option<&mut crate::app::Binding> {
        self.host_spec.as_mut().and_then(HostConfig::core_app_mut)
    }

    pub fn core_app_target(&self) -> Option<&PathBuf> {
        self.host_spec
            .as_ref()
            .and_then(HostConfig::core_app_target)
    }

    pub fn core_team_project(&self) -> Option<&crate::project::Project> {
        self.host_spec
            .as_ref()
            .and_then(HostConfig::core_team_project)
    }

    pub fn orca_spec(&self) -> Option<(&str, Option<&str>)> {
        self.host_spec.as_ref().and_then(HostConfig::orca_spec)
    }

    pub fn is_external_host(&self) -> bool {
        self.tui_host().is_some()
            || self.core_app().is_some()
            || self.adapter().is_always_external_host()
    }

    pub fn resolve_target(&mut self) -> Result<()> {
        let Some(HostConfig::HerdrCore {
            app, app_target, ..
        }) = self.host_spec.as_mut()
        else {
            return Ok(());
        };
        let Some(path) = app_target.take() else {
            return Ok(());
        };
        if app.is_some() {
            return Err("choose app or app_target, not both".into());
        }
        *app = Some(crate::app::Binding::load(&path, &self.runtime)?);
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        validate_schema_version(self.schema_version, "config")?;
        name(&self.team)?;
        name(&self.role)?;
        self.adapter().validate_config(self)?;
        self.validate_paths()?;
        self.validate_options()
    }

    fn validate_options(&self) -> Result<()> {
        if let Some(value) = &self.label {
            label(value)?;
        }
        self.validate_marker()?;
        self.validate_opencode()?;
        self.validate_agent_options()
    }

    fn validate_agent_options(&self) -> Result<()> {
        validate_optional_version(self.agent_version.as_deref())?;
        self.validate_tool_guard()?;
        validate_args(&self.agent, &self.agent_args)?;
        self.validate_optional_trust()?;
        self.validate_optional_auto_compact()?;
        initial_prompt(&self.agent, self.initial_prompt.as_deref())
    }

    fn validate_optional_auto_compact(&self) -> Result<()> {
        let Some(value) = &self.auto_compact_override else {
            return Ok(());
        };
        validate_auto_compact_override(&self.agent, value)?;
        self.adapter().validate_auto_compact_env()
    }

    fn validate_optional_trust(&self) -> Result<()> {
        if self.trust_cwd {
            validate_trust_cwd(&self.agent, &self.agent_args, &self.cwd)?;
        }
        Ok(())
    }

    fn validate_tool_guard(&self) -> Result<()> {
        let Some(guard) = &self.tool_guard else {
            return Ok(());
        };
        guard.validate(self)?;
        if self.agent == AgentKind::Codex {
            crate::tool_policy::codex::validate(&self.agent_args)?;
        }
        Ok(())
    }

    fn validate_opencode(&self) -> Result<()> {
        if let Some(options) = &self.opencode {
            options.validate()?;
        }
        if let Some(registry) = &self.feedback_registry {
            absolute(registry)?;
        }
        Ok(())
    }

    /// Team-scoped native name of this role's live Agent or terminal.
    pub fn scoped_name(&self) -> String {
        scoped_name(&self.team, &self.role)
    }

    /// Tab and pane label shown for this role.
    pub fn role_label(&self) -> String {
        self.label
            .clone()
            .unwrap_or_else(|| format!("{} · {}", self.role, self.agent.executable_name()))
    }

    /// Label of a workspace this role creates: readable, never an owner UUID.
    pub fn workspace_title(&self) -> String {
        self.tui_workspace_label()
            .map(str::to_owned)
            .unwrap_or_else(|| self.team.clone())
    }

    fn validate_marker(&self) -> Result<()> {
        let Some(instance) = &self.feedback_instance else {
            return Ok(());
        };
        crate::feedback::model::instance_dir(std::path::Path::new("/"), instance).map(|_| ())
    }

    fn validate_paths(&self) -> Result<()> {
        validate_cwd(&self.cwd)?;
        absolute(&self.store)?;
        validate_endpoint(self.endpoint_dir.as_deref())?;
        absolute(&self.runtime_binary)?;
        validate_agent_executable(&self.agent_executable)
    }

    pub fn argv(&self) -> Vec<String> {
        let mut args = vec![self.agent_executable.display().to_string()];
        if self.agent == AgentKind::OpenCode {
            args.extend(crate::opencode::prepare::arguments(self));
            return args;
        }
        let native_args = self.interactive_args();
        args.extend(self.adapter().config_extra_argv(self, &native_args));
        args.extend(native_args);
        args
    }

    pub fn native_args(&self) -> Vec<String> {
        let mut args = self.agent_args.clone();
        if let Some(guard) = &self.tool_guard {
            guard.apply(&self.agent, &mut args);
        }
        if self.trust_cwd {
            self.push_trust_cwd(&mut args);
        }
        args
    }

    fn push_trust_cwd(&self, args: &mut Vec<String>) {
        let Some(cwd) = self.cwd.to_str() else {
            return;
        };
        match self.agent {
            AgentKind::Antigravity => {
                let value = serde_json::json!({"trustedWorkspaces": [cwd]}).to_string();
                args.extend(["--settings".into(), value]);
            }
            AgentKind::Codex => {
                let key = serde_json::Value::String(cwd.into()).to_string();
                args.extend([
                    "-c".into(),
                    format!("projects={{{key}={{trust_level=\"trusted\"}}}}"),
                ]);
            }
            AgentKind::Claude | AgentKind::OpenCode => {}
        }
    }

    pub(crate) fn codex_defers_prompt(&self) -> bool {
        self.initial_prompt.is_some()
            && self
                .tool_guard
                .as_ref()
                .is_some_and(|guard| guard.codex_uses_store(&self.agent))
    }

    pub(crate) fn interactive_args(&self) -> Vec<String> {
        let mut args = self.native_args();
        if let Some(prompt) = &self.initial_prompt {
            if self.defer_initial_prompt || self.codex_defers_prompt() {
                return args;
            }
            if self.agent == AgentKind::Antigravity {
                args.push("--prompt-interactive".into());
            }
            args.push(prompt.clone());
        }
        args
    }
}
fn validate_optional_version(version: Option<&str>) -> Result<()> {
    if let Some(version) = version {
        crate::feedback::model::identifier(version)?;
    }
    Ok(())
}
fn validate_cwd(path: &std::path::Path) -> Result<()> {
    absolute(path)?;
    if !path.is_dir() {
        return Err("cwd is not a directory".into());
    }
    Ok(())
}
fn validate_agent_executable(path: &std::path::Path) -> Result<()> {
    absolute(path)?;
    if !crate::fs_util::is_executable(path) {
        return Err(format!(
            "agent executable is missing or not executable: {}",
            path.display()
        )
        .into());
    }
    Ok(())
}
fn validate_endpoint(path: Option<&std::path::Path>) -> Result<()> {
    if let Some(path) = path {
        absolute(path)?;
    }
    Ok(())
}
pub fn absolute(path: &std::path::Path) -> Result<()> {
    if !path.is_absolute() {
        return Err("path must be absolute".into());
    }
    Ok(())
}
pub fn validate_args(kind: &AgentKind, args: &[String]) -> Result<()> {
    let mut values = args.iter();
    while let Some(arg) = values.next() {
        agent_arg(kind, arg, &mut values)?;
    }
    Ok(())
}
fn agent_arg<'a>(
    kind: &AgentKind,
    arg: &str,
    values: &mut impl Iterator<Item = &'a String>,
) -> Result<()> {
    match kind {
        AgentKind::Codex => codex_arg(arg, values),
        AgentKind::Claude => claude_arg(arg, values),
        AgentKind::Antigravity => antigravity_arg(arg, values),
        AgentKind::OpenCode => match arg {
            "--auto" => Ok(()),
            _ => unsupported(),
        },
    }
}
fn antigravity_arg<'a>(arg: &str, values: &mut impl Iterator<Item = &'a String>) -> Result<()> {
    match arg {
        "--model" => model(values.next()),
        "--add-dir" => dir(values.next()),
        "--settings" => settings(values.next()),
        "--sandbox" | "--dangerously-skip-permissions" => Ok(()),
        "--mode" => antigravity_mode(values.next()),
        "--effort" => antigravity_effort(values.next()),
        _ => unsupported(),
    }
}
fn antigravity_mode(value: Option<&String>) -> Result<()> {
    match value.map(String::as_str) {
        Some("accept-edits" | "auto" | "plan") => Ok(()),
        _ => Err("Antigravity --mode requires accept-edits, auto or plan".into()),
    }
}
fn antigravity_effort(value: Option<&String>) -> Result<()> {
    match value.map(String::as_str) {
        Some("low" | "medium" | "high" | "xhigh" | "max") => Ok(()),
        _ => Err("Antigravity --effort requires low, medium, high, xhigh or max".into()),
    }
}
pub(crate) fn validate_auto_compact_override(agent: &AgentKind, value: &str) -> Result<()> {
    if *agent != AgentKind::Antigravity {
        return Err("auto_compact_override is supported for antigravity only".into());
    }
    validate_auto_compact_value(value)
}
fn validate_auto_compact_value(value: &str) -> Result<()> {
    if !is_clean_compact_token(value) {
        return Err(auto_compact_error());
    }
    if let Some(pct) = value.strip_suffix('%') {
        return validate_compact_percent(pct);
    }
    if let Some((num, scale)) = strip_compact_unit(value) {
        return validate_compact_scaled(num, scale);
    }
    validate_compact_integer(value)
}
fn is_clean_compact_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}
fn strip_compact_unit(value: &str) -> Option<(&str, f64)> {
    if let Some(num) = value.strip_suffix(['k', 'K']) {
        return Some((num, 1_000.0));
    }
    value.strip_suffix(['m', 'M']).map(|num| (num, 1_000_000.0))
}
fn validate_compact_percent(raw: &str) -> Result<()> {
    let ok = is_ascii_digits(raw) && raw.parse::<u8>().is_ok_and(|pct| (1..=100).contains(&pct));
    if !ok {
        return Err(auto_compact_error());
    }
    Ok(())
}
fn validate_compact_integer(raw: &str) -> Result<()> {
    let ok = is_ascii_digits(raw) && raw.parse::<u64>().is_ok_and(|n| n > 0);
    if !ok {
        return Err(auto_compact_error());
    }
    Ok(())
}
fn validate_compact_scaled(raw: &str, scale: f64) -> Result<()> {
    let ok = is_positive_decimal_text(raw)
        && raw
            .parse::<f64>()
            .is_ok_and(|n| (n * scale).is_finite() && n * scale >= 1.0);
    if !ok {
        return Err(auto_compact_error());
    }
    Ok(())
}
fn is_positive_decimal_text(raw: &str) -> bool {
    match raw.split_once('.') {
        None => is_ascii_digits(raw),
        Some((head, tail)) => is_ascii_digits(head) && is_ascii_digits(tail),
    }
}
fn is_ascii_digits(raw: &str) -> bool {
    !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit())
}
fn auto_compact_error() -> Box<dyn std::error::Error> {
    "auto_compact_override must be a positive integer, positive K/M shorthand (e.g. 120K, 0.5M), or 1%..100%"
        .into()
}
pub(crate) fn validate_trust_cwd(
    agent: &AgentKind,
    args: &[String],
    cwd: &std::path::Path,
) -> Result<()> {
    if !matches!(agent, AgentKind::Antigravity | AgentKind::Codex) {
        return Err("trust_cwd is supported for antigravity and codex only".into());
    }
    if *agent == AgentKind::Antigravity && args.iter().any(|arg| arg == "--settings") {
        return Err("trust_cwd conflicts with explicit Antigravity --settings".into());
    }
    let text = cwd.to_str().ok_or("trust_cwd requires a valid UTF-8 cwd")?;
    if text.chars().any(char::is_control) {
        return Err("trust_cwd forbids control characters in cwd".into());
    }
    Ok(())
}
fn codex_arg<'a>(arg: &str, values: &mut impl Iterator<Item = &'a String>) -> Result<()> {
    match arg {
        "--no-alt-screen" | "--no-daemon" => Ok(()),
        "--model" | "-m" => model(values.next()),
        "-c" | "--config" => settings(values.next()),
        "-a" | "--ask-for-approval" => codex_approval(values.next()),
        "-s" | "--sandbox" => codex_sandbox(values.next()),
        _ => unsupported(),
    }
}
fn codex_approval(value: Option<&String>) -> Result<()> {
    match value.map(String::as_str) {
        Some("on-request" | "never") => Ok(()),
        _ => Err("Codex -a/--ask-for-approval requires on-request or never".into()),
    }
}
fn codex_sandbox(value: Option<&String>) -> Result<()> {
    match value.map(String::as_str) {
        Some("read-only" | "workspace-write" | "danger-full-access") => Ok(()),
        _ => Err(
            "Codex -s/--sandbox requires read-only, workspace-write or danger-full-access".into(),
        ),
    }
}
fn claude_arg<'a>(arg: &str, values: &mut impl Iterator<Item = &'a String>) -> Result<()> {
    match arg {
        "--dangerously-skip-permissions" => Ok(()),
        "--model" => model(values.next()),
        "--settings" => settings(values.next()),
        "--add-dir" => dir(values.next()),
        _ => unsupported(),
    }
}
fn unsupported() -> Result<()> {
    Err("unsupported argument for this Agent kind; prompts/subcommands are forbidden".into())
}
fn settings(value: Option<&String>) -> Result<()> {
    let value = value.ok_or("missing --settings value")?;
    if value.is_empty() || value.contains('\0') {
        return Err("invalid --settings value".into());
    }
    Ok(())
}
fn dir(value: Option<&String>) -> Result<()> {
    let value = value.ok_or("missing --add-dir value")?;
    if value.is_empty() || value.contains('\0') || !std::path::Path::new(value).is_absolute() {
        return Err("--add-dir must be an absolute path".into());
    }
    Ok(())
}
fn model(value: Option<&String>) -> Result<()> {
    let value = value.ok_or("missing model")?;
    if value.is_empty() || value.starts_with('-') || value.contains('\0') {
        return Err("invalid model".into());
    }
    Ok(())
}

/// CrewMoor input limits for one native startup prompt, shared by all supported Agents.
pub fn initial_prompt(_kind: &AgentKind, prompt: Option<&str>) -> Result<()> {
    let Some(prompt) = prompt else {
        return Ok(());
    };
    if prompt.trim().is_empty()
        || prompt.starts_with('-')
        || prompt.len() > 4096
        || prompt.chars().any(char::is_control)
    {
        return Err("initial prompt must be 1..4096 bytes and not an option".into());
    }
    Ok(())
}
