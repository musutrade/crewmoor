use crate::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Antigravity CLI per-session auto-compaction threshold override environment variable.
pub const ANTIGRAVITY_AUTO_COMPACT_OVERRIDE_ENV: &str = "AGY_CLI_AUTO_COMPACT_OVERRIDE";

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
}
impl Runtime {
    pub fn as_decision(&self) -> crate::decisions::lifecycle::RuntimeKind {
        match self {
            Self::Tui => crate::decisions::lifecycle::RuntimeKind::Tui,
            Self::Core => crate::decisions::lifecycle::RuntimeKind::Core,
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
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(default)]
    pub agent_args: Vec<String>,
    pub app: Option<crate::app::Binding>,
    pub app_target: Option<PathBuf>,
    pub host: Option<Host>,
    pub feedback_instance: Option<String>,
    pub initial_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode: Option<crate::opencode::Options>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback_registry: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_guard: Option<crate::tool_policy::Guard>,
    /// TUI label of a newly created workspace; defaults to the team name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_label: Option<String>,
    /// TUI tab/pane label of this role; defaults to `<role> · <agent>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// TUI workspace this team already created; the role opens its own tab there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_workspace: Option<String>,
    /// Core project placement shared by the team; the role keeps its own tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_project: Option<crate::project::Project>,
    /// Explicitly pass native session-only folder trust for `cwd` (Antigravity/Codex).
    #[serde(default, skip_serializing_if = "is_false")]
    pub trust_cwd: bool,
    /// Omit Antigravity `--prompt-interactive` from launch argv so `team start` can submit
    /// `initial_prompt` once after startup settles.
    #[serde(default, skip_serializing_if = "is_false")]
    pub defer_initial_prompt: bool,
    /// Antigravity-only per-session `AGY_CLI_AUTO_COMPACT_OVERRIDE` value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_override: Option<String>,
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
    pub fn resolve_target(&mut self) -> Result<()> {
        let Some(path) = self.app_target.take() else {
            return Ok(());
        };
        if self.app.is_some() {
            return Err("choose app or app_target, not both".into());
        }
        self.app = Some(crate::app::Binding::load(&path, &self.runtime)?);
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        name(&self.team)?;
        name(&self.role)?;
        self.validate_cross_fields()?;
        self.validate_paths()?;
        if let Some(app) = &self.app {
            app.validate(&self.runtime)?;
        }
        if self.runtime == Runtime::Tui {
            self.validate_tui()?;
        }
        self.validate_options()
    }
    fn validate_cross_fields(&self) -> Result<()> {
        let reserved = crate::authority::runtime::is_reserved_core_team_name(self.team.as_bytes())?;
        let facts = self.cross_field_facts(reserved);
        let verdict = crate::authority::runtime::validate_config_cross_fields(facts)?;
        config_cross_field_result(verdict)
    }
    fn cross_field_facts(&self, reserved: bool) -> crate::decisions::lifecycle::ConfigFacts {
        crate::decisions::lifecycle::ConfigFacts {
            runtime: self.runtime.as_decision(),
            agent: self.agent.as_decision(),
            has_app: self.app.is_some(),
            has_app_target: self.app_target.is_some(),
            has_host: self.host.is_some(),
            host_has_workspace_id: self.host.as_ref().is_some_and(|h| h.workspace_id.is_some()),
            has_workspace_label: self.workspace_label.is_some(),
            has_team_workspace: self.team_workspace.is_some(),
            has_team_project: self.team_project.is_some(),
            app_has_space_id: self.app.as_ref().is_some_and(|a| a.space_id.is_some()),
            has_opencode_options: self.opencode.is_some(),
            has_feedback_instance: self.feedback_instance.is_some(),
            trust_cwd: self.trust_cwd,
            has_explicit_settings_arg: self.agent_args.iter().any(|a| a == "--settings"),
            has_auto_compact_override: self.auto_compact_override.is_some(),
            team_name_reserved_for_core: reserved,
        }
    }
    fn validate_options(&self) -> Result<()> {
        self.validate_host()?;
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
        if self.runtime == Runtime::Core {
            crate::app::check_env_program()?;
        }
        Ok(())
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
            if self.agent != AgentKind::OpenCode {
                return Err("opencode options require agent=opencode".into());
            }
            options.validate()?;
        }
        if let Some(registry) = &self.feedback_registry {
            absolute(registry)?;
        }
        Ok(())
    }
    fn validate_host_endpoint(&self) -> Result<()> {
        let Some(host) = &self.host else {
            return Ok(());
        };
        if self.runtime != Runtime::Tui {
            return Err("external host mode requires tui".into());
        }
        absolute(&host.socket)?;
        if let Some(id) = &host.workspace_id {
            native_id(id)?;
        }
        crate::feedback::model::identifier(&host.server_version)
    }
    fn validate_host(&self) -> Result<()> {
        self.validate_host_endpoint()?;
        self.validate_placement()
    }
    /// Labels and shared placement belong to one runtime; a role joins one workspace only.
    fn validate_placement(&self) -> Result<()> {
        if let Some(value) = &self.label {
            label(value)?;
        }
        let mut tui = false;
        for value in [&self.workspace_label, &self.team_workspace]
            .into_iter()
            .flatten()
        {
            tui = true;
            label(value)?;
        }
        if tui && self.runtime != Runtime::Tui {
            return Err("workspace labels and team workspace require tui".into());
        }
        self.validate_team_placement()
    }
    fn validate_team_placement(&self) -> Result<()> {
        if let Some(id) = &self.team_workspace {
            native_id(id)?;
            if self.host.as_ref().is_none_or(|h| h.workspace_id.is_some()) {
                return Err("team workspace needs a host without workspace_id".into());
            }
        }
        if self.team_project.is_some()
            && (self.runtime != Runtime::Core
                || (self.app.is_none() && self.app_target.is_none())
                || self.app.as_ref().is_some_and(|app| app.space_id.is_some()))
        {
            return Err("team project requires core project placement".into());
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
        self.workspace_label
            .clone()
            .unwrap_or_else(|| self.team.clone())
    }
    fn validate_marker(&self) -> Result<()> {
        let Some(instance) = &self.feedback_instance else {
            return Ok(());
        };
        if self.runtime == Runtime::Core && self.app.is_none() && self.agent != AgentKind::OpenCode
        {
            return Err("core feedback marker needs an existing App/core target".into());
        }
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
        if self.runtime == Runtime::Core
            && self.agent == AgentKind::Codex
            && !native_args.iter().any(|a| a == "--no-daemon")
        {
            args.push("--no-daemon".into());
        }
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
    fn validate_tui(&self) -> Result<()> {
        if !self.role.starts_with(|c: char| c.is_ascii_lowercase()) {
            return Err("official agent name must start with a lowercase letter".into());
        }
        if self
            .agent_args
            .iter()
            .any(|arg| arg.chars().any(char::is_control))
        {
            return Err("official agent start rejects control bytes in arguments".into());
        }
        Ok(())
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
const CONFIG_CROSS_FIELD_MESSAGES: &[&str] = &[
    "",
    "choose app or app_target, not both",
    "external host mode requires tui",
    "app binding requires core runtime",
    "host and app cannot both be configured",
    "workspace labels and team workspace require tui",
    "team workspace needs a host without workspace_id",
    "team project requires core project placement",
    "opencode options require agent=opencode",
    "core feedback marker needs an existing App/core target",
    "trust_cwd is supported for antigravity and codex only",
    "trust_cwd conflicts with explicit Antigravity --settings",
    "auto_compact_override is supported for antigravity only",
    "core team name collides with reserved role artifact filename",
];

fn config_cross_field_result(
    err: crate::decisions::lifecycle::ConfigCrossFieldError,
) -> Result<()> {
    if err == crate::decisions::lifecycle::ConfigCrossFieldError::Ok {
        return Ok(());
    }
    Err(CONFIG_CROSS_FIELD_MESSAGES[err as usize].into())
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
