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
pub(super) fn stop_role(
    team: &Team,
    dir: &Path,
    role: &str,
    operate: &mut impl FnMut(&Path) -> Result<Record>,
) -> Result<Value> {
    let cleaned = cleanup_role(team, dir, role);
    let stopped = stop_launched(dir, role, operate);
    combine_stop(cleaned, stopped)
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
fn combine_stop(cleaned: Result<()>, stopped: Result<Value>) -> Result<Value> {
    match (cleaned, stopped) {
        (Ok(()), Ok(value)) => Ok(value),
        (Err(cleanup), Ok(value)) => {
            Err(format!("stopped ({value}), but role cleanup failed: {cleanup}").into())
        }
        (Ok(()), Err(stop)) => Err(stop),
        (Err(cleanup), Err(stop)) => {
            Err(format!("stop failed ({stop}); role cleanup also failed: {cleanup}").into())
        }
    }
}
fn cleanup_role(team: &Team, dir: &Path, role: &str) -> Result<()> {
    let context_path = role_dir(dir, role).join("context.json");
    if !context_path.exists() {
        return Ok(());
    }
    let ctx = context(dir, role)?;
    match ctx.registration.agent {
        AgentKind::Antigravity => {
            crate::message::antigravity::revoke_instance(&team.feedback_registry, &ctx.instance)
                .map(|_| ())
        }
        AgentKind::Codex => end_codex_store(team, dir, role, &ctx),
        AgentKind::Claude | AgentKind::OpenCode => Ok(()),
    }
}
fn end_codex_store(
    team: &Team,
    dir: &Path,
    role: &str,
    ctx: &crate::feedback::Context,
) -> Result<()> {
    let Some(guard) = codex_store_guard(dir, role)? else {
        return Ok(());
    };
    let Some(session) = crate::feedback::registered_session(&team.feedback_registry, ctx)? else {
        return Ok(());
    };
    crate::tool_policy::end_codex(&guard, &session)
}
fn codex_store_guard(dir: &Path, role: &str) -> Result<Option<crate::tool_policy::Guard>> {
    let root = launch_root(dir, role);
    if !root.join("record.json").exists() {
        return Ok(None);
    }
    let record = Record::load(&root)?;
    Ok(record
        .config
        .tool_guard
        .filter(|guard| guard.codex_uses_store(&record.config.agent)))
}
