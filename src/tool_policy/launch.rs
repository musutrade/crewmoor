use super::{Policy, antigravity, claude, opencode};
use crate::{
    Result,
    config::{AgentKind, Config},
    feedback::{Context, model},
    fs_util::quote_path,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const RULES_ENV: &str = "TOOL_RULE_HOOK_RULES";
const CONTEXT_ENV: &str = "TOOL_RULE_HOOK_CONTEXT";
const VERIFY_ENV: &str = "TOOL_RULE_HOOK_VERIFY";

/// Only the exact ordered injection emitted by Guard::environment is recognized.
/// This is called after the fixed /usr/bin/env removal prefix has matched.
pub(crate) fn agent_arguments(argv: &[String]) -> Result<&[String]> {
    if !argv
        .first()
        .is_some_and(|value| value.starts_with(&format!("{RULES_ENV}=")))
    {
        return Ok(argv);
    }
    path_assignment(argv, 0, RULES_ENV)?;
    path_assignment(argv, 1, CONTEXT_ENV)?;
    let verifier = assignment(argv, 2, VERIFY_ENV)?;
    verify_arguments(verifier)?;
    Ok(&argv[3..])
}
fn assignment<'a>(argv: &'a [String], index: usize, name: &str) -> Result<&'a str> {
    argv.get(index)
        .and_then(|value| value.strip_prefix(&format!("{name}=")))
        .ok_or_else(|| "incomplete or reordered role tool-rule environment prefix".into())
}
fn path_assignment(argv: &[String], index: usize, name: &str) -> Result<()> {
    crate::config::absolute(Path::new(assignment(argv, index, name)?))
}
fn verify_arguments(value: &str) -> Result<()> {
    let argv: Vec<String> = serde_json::from_str(value)?;
    let [program, command, mode] = argv.as_slice() else {
        return Err("role tool-rule verifier argv differs".into());
    };
    if command != "tool-policy" || mode != "verify" {
        return Err("role tool-rule verifier argv differs".into());
    }
    crate::config::absolute(Path::new(program))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Guard {
    pub snapshot: PathBuf,
    pub checker: PathBuf,
    #[serde(default)]
    pub rules: Option<PathBuf>,
    #[serde(default)]
    pub verifier: Option<PathBuf>,
    #[serde(default)]
    pub codex_args: Option<Vec<String>>,
    #[serde(default)]
    pub session_store: Option<PathBuf>,
    #[serde(default)]
    pub session_scope: Option<String>,
    pub settings: Option<PathBuf>,
    pub plugin: Option<PathBuf>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    pub registry: PathBuf,
    pub context: Context,
    #[serde(default)]
    pub policy: Option<Value>,
}
pub fn prepare(config: &Config, policy: &Policy, root: &Path, context: &Context) -> Result<Guard> {
    policy.validate_role(&config.agent, &config.agent_args, &config.cwd)?;
    let policy = policy.resolve(&config.cwd);
    let snapshot = write_context(config, root, context)?;
    let mut guard = Guard {
        snapshot,
        checker: policy.checker.clone(),
        rules: Some(policy.rules.clone()),
        verifier: Some(std::env::current_exe()?),
        codex_args: None,
        session_store: policy.session_store.clone(),
        session_scope: policy.session_scope.clone(),
        settings: None,
        plugin: None,
    };
    guard.prepare_agent(config, root, &policy)?;
    Ok(guard)
}
fn write_context(config: &Config, root: &Path, context: &Context) -> Result<PathBuf> {
    let registry = config
        .feedback_registry
        .as_ref()
        .ok_or("role tool policy needs feedback_registry")?;
    let snapshot = root.join("tool-policy.json");
    let state = Snapshot {
        registry: registry.clone(),
        context: context.clone(),
        policy: None,
    };
    model::write_new(&snapshot, &serde_json::to_vec_pretty(&state)?)?;
    Ok(snapshot)
}
impl Guard {
    pub(crate) fn codex_uses_store(&self, agent: &AgentKind) -> bool {
        *agent == AgentKind::Codex && self.session_store.is_some()
    }
    fn prepare_agent(&mut self, config: &Config, root: &Path, policy: &Policy) -> Result<()> {
        match config.agent {
            AgentKind::Codex => {
                if self.session_store.is_none() {
                    self.codex_args =
                        Some(super::codex::inject(&config.agent_args, &self.command())?);
                }
                Ok(())
            }
            AgentKind::Claude => claude::prepare(self, config, root),
            AgentKind::OpenCode => opencode::prepare(self, policy),
            AgentKind::Antigravity => Ok(()),
        }
    }
    pub(crate) fn validate(&self, config: &Config) -> Result<()> {
        for path in [&self.snapshot, &self.checker]
            .into_iter()
            .chain(self.rules.as_ref())
            .chain(self.verifier.as_ref())
            .chain(self.session_store.as_ref())
            .chain(self.settings.as_ref())
            .chain(self.plugin.as_ref())
        {
            crate::config::absolute(path)?;
        }
        if self.rules.is_some() != self.verifier.is_some() {
            return Err("incomplete tool-rule-hook selection".into());
        }
        if config.feedback_instance.is_none() || config.feedback_registry.is_none() {
            return Err("tool policy requires an explicitly registered role instance".into());
        }
        if config.agent == AgentKind::Antigravity {
            self.rules
                .as_ref()
                .ok_or("Antigravity role needs independent rules")?;
            return antigravity::validate_workspace(&config.cwd, &self.checker);
        }
        self.validate_agent(&config.agent)
    }
    fn validate_agent(&self, agent: &AgentKind) -> Result<()> {
        match agent {
            AgentKind::Claude if self.settings.is_none() => {
                Err("Claude role guard needs local settings".into())
            }
            AgentKind::OpenCode if self.plugin.is_none() => {
                Err("OpenCode role guard needs its authorized local bridge".into())
            }
            AgentKind::Codex => self.validate_codex_guard(),
            _ => Ok(()),
        }
    }
    fn validate_codex_guard(&self) -> Result<()> {
        if self.session_store.is_some() && (self.plugin.is_some() || self.session_scope.is_some()) {
            return Err("Codex role guard cannot set opencode plugin or session_scope".into());
        }
        Ok(())
    }
    pub(super) fn command(&self) -> String {
        if self.rules.is_none() {
            return format!(
                "{} tool-policy hook {}",
                quote_path(&self.checker),
                quote_path(&self.snapshot)
            );
        }
        format!("{} hook", quote_path(&self.checker))
    }
    pub fn environment(&self) -> Vec<(String, String)> {
        if self.session_store.is_some() {
            return Vec::new();
        }
        let (Some(rules), Some(verifier)) = (&self.rules, &self.verifier) else {
            return Vec::new();
        };
        vec![
            (RULES_ENV.into(), rules.display().to_string()),
            (CONTEXT_ENV.into(), self.snapshot.display().to_string()),
            (
                VERIFY_ENV.into(),
                json!([verifier, "tool-policy", "verify"]).to_string(),
            ),
        ]
    }
    pub(super) fn handler(&self, claude: bool) -> Value {
        let mut handler = json!({"type":"command","command":self.command(),"timeout":10});
        if claude {
            handler["onFailure"] = json!("block");
        }
        handler
    }
    pub(crate) fn apply(&self, agent: &AgentKind, args: &mut Vec<String>) {
        match agent {
            AgentKind::Codex => {
                if self.session_store.is_some() {
                    return;
                }
                if let Some(prepared) = &self.codex_args {
                    *args = prepared.clone();
                    return;
                }
                let command = json!(self.command());
                args.extend([
                    "-c".into(),
                    "features.hooks=true".into(),
                    "-c".into(),
                    format!("hooks.PreToolUse=[{{matcher=\"^Bash$\",hooks=[{{type=\"command\",command={command},timeout=10}}]}}]"),
                ]);
                if !args.iter().any(|arg| arg == "--no-daemon") {
                    args.push("--no-daemon".into());
                }
            }
            AgentKind::Claude => {
                claude::remove_settings(args);
                if let Some(path) = &self.settings {
                    args.extend(["--settings".into(), path.display().to_string()]);
                }
            }
            AgentKind::OpenCode | AgentKind::Antigravity => {}
        }
    }
}
