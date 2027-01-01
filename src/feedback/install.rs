//! Edits only marked CrewMoor handlers in native user-level JSON files.
use super::{event, model};
use crate::{Result, config::AgentKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

const MARKER: &str = ": crewmoor-feedback-v1; exec ";
const LABEL: &str = "CrewMoor feedback (v1)";
const ANTIGRAVITY_BLOCK: &str = "crewmoor-feedback-v1";
const ANTIGRAVITY_EVENTS: [&str; 3] = ["SessionStart", "Stop", "PreInvocation"];
/// Outer Hook timeout (seconds) for callbacks that may forward within the 8s internal budget.
const FORWARD_TIMEOUT_SECS: u64 = 10;

#[derive(Debug, Deserialize, Serialize)]
pub struct Plan {
    pub agent: AgentKind,
    pub action: String,
    pub path: PathBuf,
    pub registry: PathBuf,
    pub binary: PathBuf,
    pub before_exists: bool,
    pub original_mode: u32,
    pub changed: bool,
    pub removed: Value,
    pub added: Value,
}
pub fn user_path(agent: &AgentKind) -> Result<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME unavailable")?);
    let (variable, fallback, file) = match agent {
        AgentKind::Codex => ("CODEX_HOME", ".codex", "hooks.json"),
        AgentKind::Claude => ("CLAUDE_CONFIG_DIR", ".claude", "settings.json"),
        AgentKind::Antigravity => ("ANTIGRAVITY_CLI_CONFIG_DIR", ".gemini/config", "hooks.json"),
        AgentKind::OpenCode => {
            return Err("OpenCode uses its native session API, not user hooks".into());
        }
    };
    let directory = std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(fallback));
    crate::config::absolute(&directory)?;
    Ok(directory.join(file))
}
pub fn handler(agent: &AgentKind, registry: &Path, binary: &Path) -> Value {
    let command = format!(
        "{MARKER}{} feedback hook {} {}",
        crate::fs_util::quote_path(binary),
        agent.name(),
        crate::fs_util::quote_path(registry)
    );
    let mut entry = json!({"type":"command","command":command,"timeout":FORWARD_TIMEOUT_SECS});
    if *agent != AgentKind::Antigravity {
        entry["statusMessage"] = json!(LABEL);
    }
    entry
}
fn owned(value: &Value) -> bool {
    value["statusMessage"] == LABEL && marked_command(value)
}
fn marked_command(value: &Value) -> bool {
    value["type"] == "command"
        && value["command"]
            .as_str()
            .is_some_and(|cmd| cmd.starts_with(MARKER))
}
pub fn edit(document: &Value, agent: &AgentKind, action: &str, entry: &Value) -> Result<Value> {
    let mut result = document.clone();
    let object = result
        .as_object_mut()
        .ok_or("native settings must be an object")?;
    if *agent == AgentKind::Antigravity {
        edit_antigravity(object, action, entry)?;
    } else {
        edit_grouped(object, agent, action, entry)?;
    }
    Ok(result)
}
fn edit_grouped(
    object: &mut serde_json::Map<String, Value>,
    agent: &AgentKind,
    action: &str,
    entry: &Value,
) -> Result<()> {
    if action == "uninstall" && !object.contains_key("hooks") {
        return Ok(());
    }
    let hooks = object
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("hooks must be an object")?;
    for groups in hooks.values_mut().filter_map(Value::as_array_mut) {
        remove_owned(groups);
    }
    match action {
        "install" => append_handlers(hooks, agent, entry)?,
        "uninstall" => prune_empty_hooks(object),
        _ => return Err("choose install or uninstall".into()),
    }
    Ok(())
}
fn prune_empty_hooks(object: &mut serde_json::Map<String, Value>) {
    if let Some(hooks) = object.get_mut("hooks").and_then(Value::as_object_mut) {
        hooks.retain(|_, groups| groups.as_array().is_none_or(|list| !list.is_empty()));
        if hooks.is_empty() {
            object.remove("hooks");
        }
    }
}
fn edit_antigravity(
    document: &mut serde_json::Map<String, Value>,
    action: &str,
    entry: &Value,
) -> Result<()> {
    let existing = document.get(ANTIGRAVITY_BLOCK);
    if existing.is_some_and(|block| !owns_antigravity_block(block)) {
        return Err("Antigravity hook name is already in use".into());
    }
    match action {
        "install" => {
            let mut block = antigravity_block(entry)?;
            if let Some(enabled) = existing.and_then(|block| block.get("enabled")) {
                block["enabled"] = enabled.clone();
            }
            document.insert(ANTIGRAVITY_BLOCK.into(), block);
        }
        "uninstall" => {
            document.remove(ANTIGRAVITY_BLOCK);
        }
        _ => return Err("choose install or uninstall".into()),
    }
    Ok(())
}
fn antigravity_block(entry: &Value) -> Result<Value> {
    let command = entry["command"]
        .as_str()
        .ok_or("missing Antigravity hook command")?;
    let mut stop = entry.clone();
    stop["command"] = json!(format!("{command} --stop"));
    let mut delivery = entry.clone();
    delivery["command"] = json!(format!("{command} --deliver"));
    Ok(json!({"SessionStart":[entry], "Stop":[stop], "PreInvocation":[delivery]}))
}
fn owns_antigravity_block(block: &Value) -> bool {
    block.as_object().is_some_and(|object| {
        ["SessionStart", "Stop"]
            .iter()
            .all(|event| object.contains_key(*event))
            && object
                .iter()
                .all(|(event, entry)| owned_antigravity_event(event, entry))
    })
}
fn owned_antigravity_event(event: &str, entry: &Value) -> bool {
    if event == "enabled" {
        return entry.is_boolean();
    }
    ANTIGRAVITY_EVENTS.contains(&event)
        && entry
            .as_array()
            .is_some_and(|entries| entries.len() == 1 && marked_command(&entries[0]))
}
fn append_handlers(
    hooks: &mut serde_json::Map<String, Value>,
    agent: &AgentKind,
    entry: &Value,
) -> Result<()> {
    for event in event::events(agent) {
        let groups = hooks
            .entry(*event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("hook event must be an array")?;
        groups.push(json!({"hooks":[entry]}));
    }
    Ok(())
}
fn remove_owned(groups: &mut Vec<Value>) {
    groups.retain_mut(|group| {
        let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            return true;
        };
        let before = handlers.len();
        handlers.retain(|entry| !owned(entry));
        let removed = handlers.len() != before;
        !(removed && handlers.is_empty() && group.as_object().is_some_and(|g| g.len() == 1))
    });
}
fn own_entries(document: &Value, agent: &AgentKind) -> Value {
    if *agent == AgentKind::Antigravity {
        return antigravity_entries(document);
    }
    let mut entries = Vec::new();
    if let Some(hooks) = document["hooks"].as_object() {
        for (event, groups) in hooks {
            for group in groups.as_array().into_iter().flatten() {
                for entry in group["hooks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|v| owned(v))
                {
                    entries.push(json!({"event":event,"handler":entry}));
                }
            }
        }
    }
    json!(entries)
}
fn antigravity_entries(document: &Value) -> Value {
    let block = &document[ANTIGRAVITY_BLOCK];
    if !owns_antigravity_block(block) {
        return json!([]);
    }
    Value::Array(
        ANTIGRAVITY_EVENTS
            .iter()
            .filter_map(|event| {
                let handler = block.get(*event)?.get(0)?;
                Some(json!({"event":event,"handler":handler}))
            })
            .collect(),
    )
}
pub fn preview(
    agent: AgentKind,
    action: &str,
    registry: &Path,
    binary: &Path,
    directory: &Path,
) -> Result<Plan> {
    validate_locations(&[registry, binary, directory])?;
    let path = user_path(&agent)?;
    let before = read_native(&path)?;
    let original = original_document(before.as_deref())?;
    let proposed = edit(
        &original,
        &agent,
        action,
        &handler(&agent, registry, binary),
    )?;
    let plan = Plan {
        action: action.into(),
        path: path.clone(),
        registry: registry.into(),
        binary: binary.into(),
        before_exists: before.is_some(),
        original_mode: mode(&path)?,
        changed: original != proposed,
        removed: own_entries(&original, &agent),
        added: own_entries(&proposed, &agent),
        agent,
    };
    save_preview(directory, before.as_deref(), &proposed, &plan)?;
    Ok(plan)
}
fn validate_locations(paths: &[&Path]) -> Result<()> {
    for path in paths {
        crate::config::absolute(path)?;
        crate::fs_util::quote_posix(path)?;
    }
    Ok(())
}
fn original_document(before: Option<&[u8]>) -> Result<Value> {
    match before {
        Some(bytes) => Ok(serde_json::from_slice(bytes)?),
        None => Ok(json!({})),
    }
}
fn save_preview(
    directory: &Path,
    before: Option<&[u8]>,
    proposed: &Value,
    plan: &Plan,
) -> Result<()> {
    // Review and raw backups are private: native settings may contain credentials.
    fs::DirBuilder::new().mode(0o700).create(directory)?;
    crate::fs_util::write_new_atomic_synced(
        &directory.join("before.json"),
        before.unwrap_or_default(),
    )?;
    write_json(&directory.join("after.json"), proposed)?;
    write_json(&directory.join("plan.json"), plan)
}
fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    model::write_new(path, &serde_json::to_vec_pretty(value)?)
}
fn mode(path: &Path) -> Result<u32> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.mode() & 0o777),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0o600),
        Err(e) => Err(e.into()),
    }
}
fn read_native(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err("native config must be a regular file; left untouched".into());
            }
            Ok(Some(fs::read(path)?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub fn apply(directory: &Path, rollback: bool) -> Result<Value> {
    let (plan, before, after) = read_plan(directory)?;
    let old = plan.before_exists.then_some(before.as_slice());
    let (expected, desired) = if rollback {
        (Some(after.as_slice()), old)
    } else {
        (old, Some(after.as_slice()))
    };
    let current = read_native(&plan.path)?;
    if !plan.changed || current.as_deref() == desired {
        return Ok(json!({"changed":false,"path":plan.path}));
    }
    if current.as_deref() != expected {
        return Err("native config changed since preview; no write".into());
    }
    replace(&plan, desired)?;
    Ok(
        json!({"changed":true,"path":plan.path,"rollback":rollback,"backup":directory.join("before.json")}),
    )
}
fn read_plan(directory: &Path) -> Result<(Plan, Vec<u8>, Vec<u8>)> {
    let plan: Plan = serde_json::from_slice(&fs::read(directory.join("plan.json"))?)?;
    if user_path(&plan.agent)? != plan.path {
        return Err("user config location changed".into());
    }
    let before = fs::read(directory.join("before.json"))?;
    let after = fs::read(directory.join("after.json"))?;
    verify_proposal(&plan, &before, &after)?;
    Ok((plan, before, after))
}
fn verify_proposal(plan: &Plan, before: &[u8], after: &[u8]) -> Result<()> {
    let original = if plan.before_exists {
        serde_json::from_slice(before)?
    } else {
        json!({})
    };
    let expected = edit(
        &original,
        &plan.agent,
        &plan.action,
        &handler(&plan.agent, &plan.registry, &plan.binary),
    )?;
    let actual: Value = serde_json::from_slice(after)?;
    verify_hook_document(plan, expected, actual)
}
fn verify_hook_document(plan: &Plan, expected: Value, actual: Value) -> Result<()> {
    if actual == expected || matches_prior_antigravity(plan, &expected, &actual) {
        return Ok(());
    }
    Err("proposal differs from owned-handler edit; no write".into())
}
fn matches_prior_antigravity(plan: &Plan, expected: &Value, actual: &Value) -> bool {
    if plan.agent != AgentKind::Antigravity || plan.action != "install" {
        return false;
    }
    prior_antigravity_variants(expected)
        .into_iter()
        .any(|variant| variant == *actual)
}
fn prior_antigravity_variants(expected: &Value) -> Vec<Value> {
    let mut variants = Vec::new();
    for (session_timeout, stop_timeout, pre_timeout) in [
        (FORWARD_TIMEOUT_SECS, 2, None),
        (2, 2, None),
        (2, FORWARD_TIMEOUT_SECS, Some(6)),
    ] {
        if let Some(variant) =
            antigravity_variant(expected, session_timeout, stop_timeout, pre_timeout)
        {
            variants.push(variant);
        }
    }
    variants
}
fn antigravity_variant(
    expected: &Value,
    session_timeout: u64,
    stop_timeout: u64,
    pre_timeout: Option<u64>,
) -> Option<Value> {
    let mut candidate = expected.clone();
    let block = candidate[ANTIGRAVITY_BLOCK].as_object_mut()?;
    set_timeout(block, "SessionStart", session_timeout)?;
    set_timeout(block, "Stop", stop_timeout)?;
    match pre_timeout {
        Some(timeout) => set_timeout(block, "PreInvocation", timeout)?,
        None => {
            block.remove("PreInvocation");
        }
    }
    Some(candidate)
}
fn set_timeout(
    block: &mut serde_json::Map<String, Value>,
    event: &str,
    timeout: u64,
) -> Option<()> {
    block.get_mut(event)?[0]["timeout"] = json!(timeout);
    Some(())
}
fn replace(plan: &Plan, desired: Option<&[u8]>) -> Result<()> {
    let Some(bytes) = desired else {
        fs::remove_file(&plan.path)?;
        return Ok(());
    };
    let parent = plan.path.parent().ok_or("native config has no parent")?;
    let name = plan
        .path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("native config file name must be UTF-8")?;
    model::private_dir(parent)?;
    crate::fs_util::replace_atomic_mode(parent, name, bytes, plan.original_mode & 0o777, true)
}
