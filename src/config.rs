use crate::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Tui,
    Core,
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
    pub agent_version: String,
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
}
/// An existing TUI server that CrewMoor connects to but never owns or stops.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub socket: PathBuf,
    pub server_version: String,
}
pub fn name(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 24 {
        return Err("name must have 1..24 characters".into());
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("name must contain lowercase letters, digits or -".into());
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
        absolute(&path)?;
        self.app = Some(toml::from_str(&std::fs::read_to_string(path)?)?);
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        name(&self.team)?;
        name(&self.role)?;
        self.validate_paths()?;
        if let Some(app) = &self.app {
            app.validate(&self.runtime)?;
        }
        if self.runtime == Runtime::Tui {
            self.validate_tui()?;
        }
        self.validate_options()
    }
    fn validate_options(&self) -> Result<()> {
        self.validate_host()?;
        self.validate_marker()?;
        self.validate_opencode()?;
        if let Some(guard) = &self.tool_guard {
            guard.validate(self)?;
        }
        validate_args(&self.agent, &self.agent_args)?;
        if self.tool_guard.is_some() && self.agent == AgentKind::Codex {
            crate::tool_policy::codex::validate(&self.agent_args)?;
        }
        initial_prompt(&self.agent, self.initial_prompt.as_deref())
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
    fn validate_host(&self) -> Result<()> {
        let Some(host) = &self.host else {
            return Ok(());
        };
        if self.runtime != Runtime::Tui {
            return Err("external host mode requires tui".into());
        }
        absolute(&host.socket)?;
        crate::feedback::model::identifier(&host.server_version)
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
        absolute(&self.cwd)?;
        absolute(&self.store)?;
        validate_endpoint(self.endpoint_dir.as_deref())?;
        absolute(&self.runtime_binary)?;
        absolute(&self.agent_executable)?;
        if !self.cwd.is_dir() {
            return Err("cwd is not a directory".into());
        }
        Ok(())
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
        args
    }
    pub(crate) fn interactive_args(&self) -> Vec<String> {
        let mut args = self.native_args();
        if let Some(prompt) = &self.initial_prompt {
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
        "--sandbox" => Ok(()),
        "--mode" => match values.next().map(String::as_str) {
            Some("accept-edits" | "auto" | "plan") => Ok(()),
            _ => Err("Antigravity --mode requires accept-edits, auto or plan".into()),
        },
        "--effort" => match values.next().map(String::as_str) {
            Some("low" | "medium" | "high" | "xhigh" | "max") => Ok(()),
            _ => Err("Antigravity --effort requires low, medium, high, xhigh or max".into()),
        },
        _ => unsupported(),
    }
}
fn codex_arg<'a>(arg: &str, values: &mut impl Iterator<Item = &'a String>) -> Result<()> {
    match arg {
        "--no-alt-screen" | "--no-daemon" => Ok(()),
        "--model" | "-m" => model(values.next()),
        "-c" | "--config" => settings(values.next()),
        _ => unsupported(),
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
