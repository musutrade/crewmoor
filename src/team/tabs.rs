//! Owned Herdr App tab naming for `runtime = "core"` teams via CAS `doc.set("herdr-app")`.
use super::{Team, launch_root, load};
use crate::{Result, config::Runtime, failure::NativeFailure, record::Record};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

const DOC_NAME: &str = "herdr-app";
const MAX_CAS_ATTEMPTS: usize = 3;

struct TabTarget {
    role: String,
    space_id: String,
    tab_id: String,
    handle: String,
    label: String,
}

/// Rename owned adopted Herdr App tabs for all active roles of a core team.
pub fn rename_tabs(
    dir: &Path,
    rpc: &mut impl FnMut(&str, Value) -> Result<Value>,
) -> Result<Value> {
    let team = load(dir)?;
    let roles: Vec<&str> = team
        .ordered()
        .into_iter()
        .map(|r| r.role.as_str())
        .collect();
    rename_selected(dir, &team, &roles, rpc)
}

/// Rename owned adopted Herdr App tabs for `selected` roles of a core team.
pub(super) fn rename_selected(
    dir: &Path,
    team: &Team,
    selected: &[&str],
    rpc: &mut impl FnMut(&str, Value) -> Result<Value>,
) -> Result<Value> {
    if team.runtime != Runtime::Core {
        return Err("team rename-tabs needs runtime=core".into());
    }
    let app = team.app()?;
    verify_core(&app.core_id, rpc)?;
    let (targets, owned) = collect_targets(dir, team, selected)?;
    let (version, results) = apply_cas(&targets, &owned, rpc)?;
    Ok(json!({"team_dir": dir, "version": version, "roles": results}))
}

pub(super) fn cli(args: &[String]) -> Result<Value> {
    let [dir] = args else {
        return Err("usage: crewmoor team rename-tabs TEAM_DIR".into());
    };
    let dir = Path::new(dir);
    let team = load(dir)?;
    if team.runtime != Runtime::Core {
        return Err("team rename-tabs needs runtime=core".into());
    }
    let app = team.app()?;
    let roles: Vec<&str> = team
        .ordered()
        .into_iter()
        .map(|r| r.role.as_str())
        .collect();
    rename_selected(dir, &team, &roles, &mut |method, params| {
        crate::app::exchange(&app.socket, method, params)
    })
}

/// Best-effort owned tab naming after `team bind` on core; never fails the bind itself.
pub(super) fn best_effort_for_roles(dir: &Path, roles: &[&str]) {
    let Ok(team) = load(dir) else { return };
    if team.runtime != Runtime::Core {
        return;
    }
    if let Ok(app) = team.app() {
        let _ = rename_selected(dir, &team, roles, &mut |method, params| {
            crate::app::exchange(&app.socket, method, params)
        });
    }
}

fn verify_core(
    expected_id: &str,
    rpc: &mut impl FnMut(&str, Value) -> Result<Value>,
) -> Result<()> {
    let status = rpc("server.status", json!({}))?;
    if status["core"]["id"].as_str() != Some(expected_id) {
        return Err("configured App core identity differs".into());
    }
    Ok(())
}

fn collect_targets(
    dir: &Path,
    team: &Team,
    selected: &[&str],
) -> Result<(Vec<TabTarget>, BTreeSet<String>)> {
    let mut owned = BTreeSet::new();
    let mut targets = Vec::new();
    for role in team.ordered() {
        if let Some(target) = role_target(dir, &role.role)? {
            owned.insert(target.handle.clone());
            if selected.contains(&role.role.as_str()) {
                targets.push(target);
            }
        }
    }
    Ok((targets, owned))
}

fn role_target(dir: &Path, role: &str) -> Result<Option<TabTarget>> {
    let root = launch_root(dir, role);
    if !root.join("record.json").exists() {
        return Ok(None);
    }
    let record = Record::load(&root)?;
    let (Some(handle), Some(app)) = (record.handle.as_deref(), record.config.app.as_ref()) else {
        return Ok(None);
    };
    if record.phase.is_stopped() {
        return Ok(None);
    }
    let (space_id, tab_id) = app.local_ids()?;
    Ok(Some(TabTarget {
        role: role.into(),
        space_id: space_id.into(),
        tab_id: tab_id.into(),
        handle: handle.into(),
        label: record.config.role_label(),
    }))
}

fn apply_cas(
    targets: &[TabTarget],
    owned: &BTreeSet<String>,
    rpc: &mut impl FnMut(&str, Value) -> Result<Value>,
) -> Result<(u64, Vec<Value>)> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let (version, value, changed, results) = read_and_patch(targets, owned, rpc)?;
        if !changed {
            return Ok((version, results));
        }
        match commit_layout(value, version, rpc) {
            Ok(next) => return Ok((next, results)),
            Err(error) if should_retry(error.as_ref(), attempt) => continue,
            Err(error) => return Err(error),
        }
    }
}

fn read_and_patch(
    targets: &[TabTarget],
    owned: &BTreeSet<String>,
    rpc: &mut impl FnMut(&str, Value) -> Result<Value>,
) -> Result<(u64, Value, bool, Vec<Value>)> {
    let doc = rpc("doc.get", json!({"name": DOC_NAME}))?;
    let version = doc["version"]
        .as_u64()
        .ok_or("App layout document version missing")?;
    let mut value = doc.get("value").cloned().unwrap_or(Value::Null);
    let (changed, results) = update_layout(&mut value, targets, owned);
    Ok((version, value, changed, results))
}

fn commit_layout(
    value: Value,
    version: u64,
    rpc: &mut impl FnMut(&str, Value) -> Result<Value>,
) -> Result<u64> {
    let written = rpc(
        "doc.set",
        json!({"name": DOC_NAME, "value": value, "version": version}),
    )?;
    Ok(written["version"].as_u64().unwrap_or(version + 1))
}

fn should_retry(error: &(dyn std::error::Error + 'static), attempt: usize) -> bool {
    attempt < MAX_CAS_ATTEMPTS
        && error
            .downcast_ref::<NativeFailure>()
            .is_some_and(|failure| failure.code == "conflict")
}

fn update_layout(
    value: &mut Value,
    targets: &[TabTarget],
    owned: &BTreeSet<String>,
) -> (bool, Vec<Value>) {
    let Some(spaces) = value.get_mut("spaces").and_then(Value::as_array_mut) else {
        let skipped = targets
            .iter()
            .map(|t| role_result(t, "not-adopted"))
            .collect();
        return (false, skipped);
    };
    let mut changed = false;
    let mut results = Vec::with_capacity(targets.len());
    for target in targets {
        let status = rename_one_tab(spaces, target, owned);
        changed |= status == "renamed";
        results.push(role_result(target, status));
    }
    (changed, results)
}

fn role_result(target: &TabTarget, status: &str) -> Value {
    json!({
        "role": target.role,
        "handle": target.handle,
        "tab_id": target.tab_id,
        "label": target.label,
        "status": status,
    })
}

fn rename_one_tab(
    spaces: &mut [Value],
    target: &TabTarget,
    owned: &BTreeSet<String>,
) -> &'static str {
    let Some(tab) = find_tab(spaces, &target.space_id, &target.tab_id) else {
        return "not-adopted";
    };
    if !tab_owned_by_team(tab, &target.handle, owned) {
        return "shared-tab-skipped";
    }
    if tab.get("name").and_then(Value::as_str) == Some(target.label.as_str()) {
        return "unchanged";
    }
    tab["name"] = Value::String(target.label.clone());
    "renamed"
}

fn find_tab<'a>(spaces: &'a mut [Value], space_id: &str, tab_id: &str) -> Option<&'a mut Value> {
    let space = spaces
        .iter_mut()
        .find(|s| s.get("id").and_then(Value::as_str) == Some(space_id))?;
    space
        .get_mut("tabs")
        .and_then(Value::as_array_mut)?
        .iter_mut()
        .find(|t| t.get("id").and_then(Value::as_str) == Some(tab_id))
}

fn tab_owned_by_team(tab: &Value, handle: &str, owned: &BTreeSet<String>) -> bool {
    let mut terminals = Vec::new();
    if let Some(root) = tab.get("root") {
        collect_terminals(root, &mut terminals);
    }
    terminals.iter().any(|t| t == handle) && terminals.iter().all(|t| owned.contains(t))
}

fn collect_terminals(node: &Value, out: &mut Vec<String>) {
    if let Some(terminal) = node.pointer("/content/terminal").and_then(Value::as_str) {
        out.push(terminal.into());
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            collect_terminals(child, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team::Team;

    #[test]
    fn best_effort_for_roles_returns_silently_when_team_missing() {
        let dir = tempfile::tempdir().unwrap();
        best_effort_for_roles(dir.path(), &["dispatcher", "dev"]);
        let tui_example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/team-tui.toml");
        let tui_team: Team =
            toml::from_str(&std::fs::read_to_string(tui_example).unwrap()).unwrap();
        std::fs::write(
            dir.path().join("team.json"),
            serde_json::to_vec(&tui_team).unwrap(),
        )
        .unwrap();
        best_effort_for_roles(dir.path(), &["lead", "worker"]);
        let core_example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/team-core.toml");
        let core_team: Team =
            toml::from_str(&std::fs::read_to_string(core_example).unwrap()).unwrap();
        std::fs::write(
            dir.path().join("team.json"),
            serde_json::to_vec(&core_team).unwrap(),
        )
        .unwrap();
        best_effort_for_roles(dir.path(), &["lead", "worker"]);
    }
}
