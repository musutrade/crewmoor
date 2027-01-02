//! Owned Herdr App tab naming for `runtime = "core"` teams via CAS `doc.set("herdr-app")`.
use super::{Team, launch_root, load};
use crate::{Result, failure::NativeFailure, record::Record};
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
    if !team.adapter().supports_tab_rename() {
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
    if !team.adapter().supports_tab_rename() {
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
    if !team.adapter().supports_tab_rename() {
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
    let (Some(handle), Some(app)) = (record.handle.as_deref(), record.config.core_app()) else {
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
    let (changed, results) = update_layout(&mut value, targets, owned)?;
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
) -> Result<(bool, Vec<Value>)> {
    let Some(spaces) = value.get_mut("spaces").and_then(Value::as_array_mut) else {
        let skipped = targets
            .iter()
            .map(|t| role_result(t, "not-adopted"))
            .collect();
        return Ok((false, skipped));
    };
    let mut changed = false;
    let mut results = Vec::with_capacity(targets.len());
    for target in targets {
        let shared_role = is_shared_role_tab(targets, target);
        let status = rename_one_tab(spaces, target, owned, shared_role)?;
        changed |= status == "renamed";
        results.push(role_result(target, status));
    }
    Ok((changed, results))
}

fn is_shared_role_tab(targets: &[TabTarget], current: &TabTarget) -> bool {
    targets
        .iter()
        .filter(|other| other.space_id == current.space_id && other.tab_id == current.tab_id)
        .count()
        > 1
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
    shared_by_multiple_roles: bool,
) -> Result<&'static str> {
    use crate::decisions::lifecycle::TabRenameDecision;
    let Some(tab) = find_tab(spaces, &target.space_id, &target.tab_id) else {
        return Ok(decision_label(
            crate::authority::runtime::decide_tab_rename(
                false,
                false,
                shared_by_multiple_roles,
                false,
            )?,
        ));
    };
    let tab_owned = tab_owned_by_team(tab, &target.handle, owned)?;
    let name_matches = tab.get("name").and_then(Value::as_str) == Some(target.label.as_str());
    let decision = crate::authority::runtime::decide_tab_rename(
        true,
        tab_owned,
        shared_by_multiple_roles,
        name_matches,
    )?;
    if decision == TabRenameDecision::Rename {
        tab["name"] = Value::String(target.label.clone());
    }
    Ok(decision_label(decision))
}

const TAB_RENAME_LABELS: &[&str] = &[
    "not-adopted",
    "shared-tab-skipped",
    "shared-role-conflict",
    "unchanged",
    "renamed",
];

fn decision_label(decision: crate::decisions::lifecycle::TabRenameDecision) -> &'static str {
    TAB_RENAME_LABELS[decision as usize]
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

fn tab_owned_by_team(tab: &Value, handle: &str, owned: &BTreeSet<String>) -> Result<bool> {
    let Some(root) = tab.get("root") else {
        return Ok(crate::authority::runtime::tab_owned_by_team(
            false, false, 0, 0, 0,
        )?);
    };
    let mut terminals = Vec::new();
    let mut non_terminal = 0u64;
    inspect_nodes(root, &mut terminals, &mut non_terminal);
    let has_target = terminals.iter().any(|t| t == handle);
    let owned_count = terminals.iter().filter(|t| owned.contains(*t)).count() as u64;
    Ok(crate::authority::runtime::tab_owned_by_team(
        true,
        has_target,
        terminals.len() as u64,
        owned_count,
        non_terminal,
    )?)
}

fn inspect_nodes(node: &Value, terminals: &mut Vec<String>, non_terminal: &mut u64) {
    if let Some(children) = node.get("children") {
        inspect_children(children, terminals, non_terminal);
        return;
    }
    inspect_leaf(node, terminals, non_terminal);
}

fn inspect_children(children: &Value, terminals: &mut Vec<String>, non_terminal: &mut u64) {
    let Some(items) = children.as_array() else {
        *non_terminal += 1;
        return;
    };
    if items.is_empty() {
        *non_terminal += 1;
        return;
    }
    for child in items {
        inspect_nodes(child, terminals, non_terminal);
    }
}

fn inspect_leaf(node: &Value, terminals: &mut Vec<String>, non_terminal: &mut u64) {
    if let Some(terminal) = pure_terminal_leaf(node) {
        terminals.push(terminal.to_owned());
    } else {
        *non_terminal += 1;
    }
}

fn pure_terminal_leaf(node: &Value) -> Option<&str> {
    let content = node.get("content")?.as_object()?;
    if content.len() != 1 {
        return None;
    }
    content.get("terminal")?.as_str()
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
