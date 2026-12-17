use super::{Team, context, launch_root, load, role_dir};
use crate::{Result, config::AgentKind, record::Record};
use serde_json::{Value, json};
use std::path::Path;

/// Call the existing stop once for each launched role that is not already ended.
pub fn stop(dir: &Path, operate: &mut impl FnMut(&Path) -> Result<Record>) -> Result<Value> {
    let team = load(dir)?;
    let mut results = Vec::new();
    let mut failed = false;
    for role in team.ordered() {
        let result = stop_role(&team, dir, &role.role, operate);
        failed |= result.is_err();
        let result = result.unwrap_or_else(|e| json!({"error":e.to_string()}));
        results.push(json!({"role":role.role,"result":result}));
    }
    let summary = json!({"team_dir":dir,"roles":results});
    if failed {
        return Err(format!("team stop incomplete; evidence retained: {summary}").into());
    }
    Ok(summary)
}
fn stop_role(
    team: &Team,
    dir: &Path,
    role: &str,
    operate: &mut impl FnMut(&Path) -> Result<Record>,
) -> Result<Value> {
    let revoked = revoke_role_tickets(team, dir, role);
    let stopped = stop_launched(dir, role, operate);
    combine_stop(revoked, stopped)
}
fn stop_launched(
    dir: &Path,
    role: &str,
    operate: &mut impl FnMut(&Path) -> Result<Record>,
) -> Result<Value> {
    let root = launch_root(dir, role);
    if !root.join("record.json").exists() {
        return Ok(json!("not-launched"));
    }
    let record = Record::load(&root)?;
    if record.phase.is_stopped() {
        return Ok(json!(record.phase));
    }
    let stopped = operate(&root)?;
    Ok(json!(stopped.phase))
}
fn combine_stop(revoked: Result<()>, stopped: Result<Value>) -> Result<Value> {
    match (revoked, stopped) {
        (Ok(()), Ok(value)) => Ok(value),
        (Err(revoke), Ok(value)) => {
            Err(format!("stopped ({value}), but ticket revocation failed: {revoke}").into())
        }
        (Ok(()), Err(stop)) => Err(stop),
        (Err(revoke), Err(stop)) => {
            Err(format!("stop failed ({stop}); ticket revocation also failed: {revoke}").into())
        }
    }
}
fn revoke_role_tickets(team: &Team, dir: &Path, role: &str) -> Result<()> {
    let context_path = role_dir(dir, role).join("context.json");
    if !context_path.exists() {
        return Ok(());
    }
    let context = context(dir, role)?;
    if context.registration.agent == AgentKind::Antigravity {
        crate::message::antigravity::revoke_instance(&team.feedback_registry, &context.instance)?;
    }
    Ok(())
}
