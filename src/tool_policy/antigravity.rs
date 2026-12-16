use crate::{Result, fs_util::quote_path};
use serde_json::{Value, json};
use std::{fs, path::Path};

pub(super) fn validate(cwd: &Path, checker: &Path) -> Result<()> {
    validate_workspace(cwd, checker)?;
    let mut command = std::process::Command::new(checker);
    command.arg("antigravity-hook");
    let output = super::hook::forward(command, &json!({}))
        .map_err(|error| format!("checker does not support the Antigravity hook: {error}"))?;
    if output["decision"] != "deny" {
        return Err("checker did not return a native Antigravity denial".into());
    }
    Ok(())
}
pub(super) fn validate_workspace(cwd: &Path, checker: &Path) -> Result<()> {
    let path = cwd.join(".agents/hooks.json");
    let source = fs::read(&path).map_err(|error| {
        format!(
            "Antigravity role needs its workspace hook at {}: {error}",
            path.display()
        )
    })?;
    let document: Value = serde_json::from_slice(&source)?;
    let command = format!("{} antigravity-hook", quote_path(checker));
    let expected = json!({"PreToolUse":[{"matcher":"^run_command$","hooks":[
        {"type":"command","command":command,"timeout":10}
    ]}]});
    if document["crewmoor-tool-rule-hook-v1"] != expected {
        return Err(format!(
            "{} must declare the fixed crewmoor-tool-rule-hook-v1 handler",
            path.display()
        )
        .into());
    }
    Ok(())
}
