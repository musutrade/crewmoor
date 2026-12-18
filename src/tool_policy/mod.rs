//! Role selection and trusted identity adapter for the independent hook.
mod antigravity;
mod claude;
pub(crate) mod codex;
mod hook;
mod launch;
mod opencode;
mod store;
use crate::Result;
pub use hook::cli;
pub(crate) use launch::agent_arguments;
pub use launch::{Guard, prepare};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
pub(crate) use store::{
    SessionState, bind_codex, end_codex, query_session, update_rules_file, update_session,
};
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub checker: PathBuf,
    pub rules: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode_plugin: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_store: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_scope: Option<String>,
}
impl Policy {
    pub fn resolve(&self, cwd: &std::path::Path) -> Self {
        Self {
            checker: cwd.join(&self.checker),
            rules: cwd.join(&self.rules),
            opencode_plugin: self.opencode_plugin.as_ref().map(|path| cwd.join(path)),
            session_store: self.session_store.as_ref().map(|path| cwd.join(path)),
            session_scope: self.session_scope.clone(),
        }
    }
    pub(crate) fn validate_role(
        &self,
        kind: &crate::config::AgentKind,
        args: &[String],
        cwd: &std::path::Path,
    ) -> Result<()> {
        self.validate_raw_role(kind)?;
        let resolved = self.resolve(cwd);
        resolved.validate()?;
        crate::config::validate_args(kind, args)?;
        resolved.validate_resolved_role(kind, args, cwd)
    }
    fn validate_raw_role(&self, kind: &crate::config::AgentKind) -> Result<()> {
        if *kind == crate::config::AgentKind::Codex
            && let Some(store) = &self.session_store
        {
            crate::config::absolute(store)?;
        }
        Ok(())
    }
    fn validate_resolved_role(
        &self,
        kind: &crate::config::AgentKind,
        args: &[String],
        cwd: &std::path::Path,
    ) -> Result<()> {
        match kind {
            crate::config::AgentKind::Antigravity => {
                self.reject_session_fields("Antigravity")?;
                antigravity::validate(cwd, &self.checker)
            }
            crate::config::AgentKind::Codex => self.validate_codex(args),
            crate::config::AgentKind::Claude => {
                self.reject_session_fields("Claude")?;
                claude::validate(args, cwd)
            }
            crate::config::AgentKind::OpenCode => self.validate_opencode(),
        }
    }
    fn validate_codex(&self, args: &[String]) -> Result<()> {
        if self.opencode_plugin.is_some() || self.session_scope.is_some() {
            return Err("Codex role cannot set opencode_plugin or session_scope".into());
        }
        if self.session_store.is_none() {
            codex::validate(args)?;
        }
        Ok(())
    }
    fn validate_opencode(&self) -> Result<()> {
        if self.opencode_plugin.is_none()
            || self.session_store.is_none()
            || self.session_scope.is_none()
        {
            return Err(
                "OpenCode role needs opencode_plugin, session_store and session_scope".into(),
            );
        }
        Ok(())
    }
    fn reject_session_fields(&self, label: &str) -> Result<()> {
        if self.opencode_plugin.is_some()
            || self.session_store.is_some()
            || self.session_scope.is_some()
        {
            return Err(format!(
                "{label} role cannot set opencode_plugin, session_store or session_scope"
            )
            .into());
        }
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        crate::config::absolute(&self.checker)?;
        crate::config::absolute(&self.rules)?;
        self.validate_selection()?;
        self.validate_checker()?;
        self.validate_rules()
    }
    fn validate_selection(&self) -> Result<()> {
        if let Some(plugin) = &self.opencode_plugin {
            validate_opencode_plugin(plugin)?;
        }
        if let Some(store) = &self.session_store {
            validate_session_store(store)?;
        }
        if let Some(scope) = &self.session_scope {
            crate::feedback::model::identifier(scope)?;
        }
        Ok(())
    }
    fn validate_checker(&self) -> Result<()> {
        if !crate::fs_util::is_executable(&self.checker) {
            return Err("tool-rule-hook checker must be an executable file".into());
        }
        Ok(())
    }
    fn validate_rules(&self) -> Result<()> {
        let mut command = std::process::Command::new(&self.checker);
        command.args(["validate"]).arg(&self.rules);
        let output = crate::transport::output(&mut command, std::time::Duration::from_secs(6))?;
        if !output.status.success() {
            return Err(format!(
                "tool-rule-hook rules validation failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(())
    }
}
fn validate_opencode_plugin(plugin: &std::path::Path) -> Result<()> {
    crate::config::absolute(plugin)?;
    if !plugin.join("index.ts").is_file() {
        return Err("export the independent OpenCode bridge before selecting it".into());
    }
    Ok(())
}
fn validate_session_store(store: &std::path::Path) -> Result<()> {
    crate::config::absolute(store)?;
    if store.exists() && !store.is_dir() {
        return Err("session_store must be a directory".into());
    }
    Ok(())
}
