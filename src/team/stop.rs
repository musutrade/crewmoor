use super::{Team, context, launch_root, load, role_dir};
use crate::{Result, config::AgentKind, record::Record};
use serde_json::{Value, json};
use std::path::Path;

/// Call the existing stop once for each launched role (workers first, dispatcher last).
pub fn stop(dir: &Path, operate: &mut impl FnMut(&Path) -> Result<Record>) -> Result<Value> {
    let team = load(dir)?;
    let mut results = Vec::new();
    let mut failed = false;
    for role in team.stop_ordered()? {
        let result = stop_role_locked(&team, dir, &role.role, operate);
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
fn stop_role_locked(
    team: &Team,
    dir: &Path,
    role: &str,
    operate: &mut impl FnMut(&Path) -> Result<Record>,
) -> Result<Value> {
    let root = role_dir(dir, role);
    let _lock = if root.is_dir() {
        Some(crate::record::Lock::take(&root)?)
    } else {
        None
    };
    stop_role(team, dir, role, operate)
}
pub(super) fn stop_role(
    team: &Team,
    dir: &Path,
    role: &str,
    operate: &mut impl FnMut(&Path) -> Result<Record>,
) -> Result<Value> {
    let (stopped_value, has_record, phase_after) = stop_launched(dir, role, operate)?;
    let cleaned = run_post_stop_cleanup(team, dir, role, has_record, phase_after);
    combine_stop(cleaned, Ok(stopped_value))
}
fn stop_launched(
    dir: &Path,
    role: &str,
    operate: &mut impl FnMut(&Path) -> Result<Record>,
) -> Result<(Value, bool, crate::decisions::lifecycle::Phase)> {
    let root = launch_root(dir, role);
    if !root.join("record.json").exists() {
        return Ok((
            json!("not-launched"),
            false,
            crate::decisions::lifecycle::Phase::Prepared,
        ));
    }
    let record = Record::load(&root)?;
    if record.phase.is_stopped() {
        return Ok((json!(record.phase), true, record.phase.as_decision()));
    }
    let stopped = operate(&root)?;
    Ok((json!(stopped.phase), true, stopped.phase.as_decision()))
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
fn run_post_stop_cleanup(
    team: &Team,
    dir: &Path,
    role: &str,
    has_record: bool,
    phase_after: crate::decisions::lifecycle::Phase,
) -> Result<()> {
    use crate::decisions::lifecycle::PostStopCleanupAction;
    let has_context = role_dir(dir, role).join("context.json").exists();
    if !has_context {
        return Ok(());
    }
    let ctx = context(dir, role)?;
    let action = crate::authority::runtime::plan_role_stop_cleanup(
        true,
        has_record,
        phase_after,
        has_context,
        ctx.registration.agent.as_decision(),
    )?;
    match action {
        PostStopCleanupAction::NoCleanup => Ok(()),
        PostStopCleanupAction::RevokeAntigravity => {
            crate::message::antigravity::revoke_instance(&team.feedback_registry, &ctx.instance)
                .map(|_| ())
        }
        PostStopCleanupAction::EndCodexStore | PostStopCleanupAction::EndOpenCodeSession => {
            end_session_store(team, dir, role, &ctx)
        }
    }
}
fn end_session_store(
    team: &Team,
    dir: &Path,
    role: &str,
    ctx: &crate::feedback::Context,
) -> Result<()> {
    let Some((agent, guard)) = session_store_guard(dir, role)? else {
        return Ok(());
    };
    let Some(session) = crate::feedback::registered_session(&team.feedback_registry, ctx)? else {
        return Ok(());
    };
    crate::tool_policy::end_session(&guard, &agent, &session)
}
fn session_store_guard(
    dir: &Path,
    role: &str,
) -> Result<Option<(AgentKind, crate::tool_policy::Guard)>> {
    let root = launch_root(dir, role);
    if !root.join("record.json").exists() {
        return Ok(None);
    }
    let record = Record::load(&root)?;
    let agent = record.config.agent;
    Ok(record
        .config
        .tool_guard
        .filter(|guard| guard.session_store.is_some())
        .map(|guard| (agent, guard)))
}
