use super::Guard;
use crate::{Result, config::Config, feedback::model};
use serde_json::{Value, json};
use std::{fs, path::Path};

pub(super) fn prepare(guard: &mut Guard, config: &Config, root: &Path) -> Result<()> {
    let mut document = claude_document(&config.agent_args, &config.cwd, guard.handler(true))?;
    claude_environment(guard, &mut document)?;
    let path = root.join("tool-policy-claude-settings.json");
    model::write_new(&path, &serde_json::to_vec_pretty(&document)?)?;
    guard.settings = Some(path);
    Ok(())
}
fn claude_environment(guard: &Guard, document: &mut Value) -> Result<()> {
    let object = document
        .as_object_mut()
        .ok_or("Claude settings must be an object")?;
    let env = object
        .entry("env")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Claude settings env must be an object")?;
    for (key, value) in guard.environment() {
        env.insert(key, json!(value));
    }
    Ok(())
}
pub(super) fn validate(args: &[String], cwd: &Path) -> Result<()> {
    claude_document(args, cwd, json!({"type":"command","command":"fixed hook"})).map(|_| ())
}
fn claude_document(args: &[String], cwd: &Path, handler: Value) -> Result<Value> {
    let mut document = claude_settings(args, cwd)?;
    let object = document
        .as_object_mut()
        .ok_or("Claude --settings must be an object")?;
    validate_claude_hooks_enabled(object)?;
    validate_claude_environment(object.get("env"))?;
    let hooks = object
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Claude hooks must be an object")?;
    let entries = hooks
        .entry("PreToolUse")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("Claude PreToolUse must be an array")?;
    entries.push(json!({"matcher":"^Bash$","hooks":[handler]}));
    Ok(document)
}
fn validate_claude_hooks_enabled(object: &serde_json::Map<String, Value>) -> Result<()> {
    if object.contains_key("disableAllHooks") || object.contains_key("allowManagedHooksOnly") {
        return Err(
            "Claude settings cannot set disableAllHooks or allowManagedHooksOnly on a guarded role"
                .into(),
        );
    }
    Ok(())
}
fn validate_claude_environment(value: Option<&Value>) -> Result<()> {
    if let Some(value) = value {
        let env = value
            .as_object()
            .ok_or("Claude settings env must be an object")?;
        if env.keys().any(|key| key.starts_with("TOOL_RULE_HOOK_")) {
            return Err(
                "Claude explicit settings env conflicts with role hook process environment".into(),
            );
        }
    }
    Ok(())
}
fn claude_settings(args: &[String], cwd: &Path) -> Result<Value> {
    if args
        .iter()
        .filter(|arg| arg.as_str() == "--settings")
        .count()
        > 1
    {
        return Err("role hook requires at most one Claude --settings source".into());
    }
    let Some(index) = args.iter().rposition(|arg| arg == "--settings") else {
        return Ok(json!({}));
    };
    let input = args
        .get(index + 1)
        .ok_or("Claude --settings value missing")?;
    let text = if input.trim_start().starts_with('{') {
        input.clone()
    } else {
        fs::read_to_string(cwd.join(input))?
    };
    Ok(serde_json::from_str(&text)?)
}
pub(super) fn remove_settings(args: &mut Vec<String>) {
    while let Some(index) = args.iter().position(|arg| arg == "--settings") {
        let end = (index + 2).min(args.len());
        args.drain(index..end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::AgentKind,
        tool_policy::{self, Policy},
    };

    #[test]
    fn relative_claude_settings_use_the_role_startup_directory() {
        const CHILD: &str = "CM6465_ROLE_SETTINGS_PROBE_CHILD";
        if let Some(role) = std::env::var_os(CHILD) {
            relative_settings_probe(Path::new(&role));
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let role = root.path().join("role");
        let dispatcher = root.path().join("dispatcher");
        fs::create_dir(&role).unwrap();
        fs::create_dir(&dispatcher).unwrap();
        let role_text = "{\"env\":{\"SETTINGS_ORIGIN\":\"role\"}}";
        let dispatcher_text = "{\"env\":{\"SETTINGS_ORIGIN\":\"dispatcher\"}}";
        fs::write(role.join("native-settings.json"), role_text).unwrap();
        fs::write(dispatcher.join("native-settings.json"), dispatcher_text).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tool_policy::claude::tests::relative_claude_settings_use_the_role_startup_directory",
            ])
            .env(CHILD, &role)
            .current_dir(&dispatcher)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(
            fs::read_to_string(role.join("native-settings.json")).unwrap(),
            role_text
        );
        assert_eq!(
            fs::read_to_string(dispatcher.join("native-settings.json")).unwrap(),
            dispatcher_text
        );
    }
    fn relative_settings_probe(role: &Path) {
        use crate::feedback::{self, Evidence, Registration};
        let context = feedback::register(
            role,
            Registration {
                team: "policy-team".into(),
                role: "builder".into(),
                task: "settings-probe".into(),
                cwd: role.into(),
                agent: AgentKind::Claude,
                agent_version: Some("synthetic".into()),
                evidence: Evidence::Synthetic,
                native_session_id: Some("native-main".into()),
            },
        )
        .unwrap();
        let config: Config = serde_json::from_value(json!({
            "team":"policy-team","role":"builder","runtime":"tui","cwd":role,"store":role,
            "runtime_binary":"/bin/false","runtime_version":"synthetic","agent":"claude",
            "agent_executable":"/bin/false","agent_version":"synthetic","feedback_registry":role,
            "feedback_instance":context.instance,"agent_args":["--settings","native-settings.json"]
        }))
        .unwrap();
        let policy: Policy =
            serde_json::from_value(json!({"checker":"/bin/true","rules":role.join("rules.json")}))
                .unwrap();
        let guard = tool_policy::prepare(&config, &policy, role, &context).unwrap();
        let settings: Value =
            serde_json::from_slice(&fs::read(guard.settings.unwrap()).unwrap()).unwrap();
        assert_eq!(settings["env"]["SETTINGS_ORIGIN"], "role");
        let inline = vec![
            "--settings".into(),
            "{\"env\":{\"SETTINGS_ORIGIN\":\"inline\"}}".into(),
        ];
        assert_eq!(
            claude_settings(&inline, role).unwrap()["env"]["SETTINGS_ORIGIN"],
            "inline"
        );
        let mut dangling = vec!["--model".into(), "sonnet".into(), "--settings".into()];
        remove_settings(&mut dangling);
        assert_eq!(dangling, vec!["--model", "sonnet"]);
    }
}
