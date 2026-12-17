use super::{
    ANTIGRAVITY_START_STAGGER_ENV, AntigravityPacing, Clock, Role, Team, launch_root,
    model::Shared, new_dir, parse_ms, prompt, role_dir,
};
use crate::{
    Result,
    config::{AgentKind, Config},
    feedback::{self, model},
    record::Record,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const DEFAULT_ANTIGRAVITY_START_STAGGER_MS: u64 = 2_000;

/// Create `<state>/teams/<team>/` and start every role once, dispatcher first.
/// `layout` reads the App document for explicit-space placement before any launch.
pub fn start(
    team: Team,
    state: &Path,
    layout: &mut impl FnMut(&crate::app::Binding) -> Result<Value>,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<Value> {
    start_with_stagger(team, state, Duration::ZERO, &mut |_| {}, layout, launch)
}
/// Start every role once, pacing consecutive Antigravity launches by `antigravity_gap`.
pub fn start_with_stagger(
    team: Team,
    state: &Path,
    antigravity_gap: Duration,
    pause: &mut impl FnMut(Duration),
    layout: &mut impl FnMut(&crate::app::Binding) -> Result<Value>,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<Value> {
    let mut clock = Clock {
        now: Instant::now,
        pause,
    };
    start_with_pacing(
        team,
        state,
        AntigravityPacing {
            start_stagger: antigravity_gap,
            prompt_delay: Duration::ZERO,
        },
        &mut clock,
        layout,
        launch,
        &mut |_, _| Ok(()),
    )
}
/// Start every role once with Antigravity launch stagger and optional deferred `initial_prompt`.
pub fn start_with_pacing<N, P>(
    team: Team,
    state: &Path,
    pacing: AntigravityPacing,
    clock: &mut Clock<N, P>,
    layout: &mut impl FnMut(&crate::app::Binding) -> Result<Value>,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
    send_prompt: &mut impl FnMut(&Record, &str) -> Result<()>,
) -> Result<Value>
where
    N: FnMut() -> Instant,
    P: FnMut(Duration),
{
    team.validate_for_launch()?;
    team.check_placement(layout)?;
    let dir = create(&team, state)?;
    let mut roles = Vec::new();
    let mut deferred = Vec::new();
    let mut shared = Shared::default();
    let mut antigravity_started = false;
    for role in team.ordered() {
        stagger_antigravity(
            &role.agent,
            &mut antigravity_started,
            pacing.start_stagger,
            &mut clock.pause,
        );
        let defer = prompt::should_defer(
            &role.agent,
            role.initial_prompt.as_deref(),
            pacing.prompt_delay,
        );
        let (summary, record) = start_member(&team, role, &dir, &mut shared, defer, launch)
            .map_err(|e| start_error(&dir, &role.role, &roles, e))?;
        let index = roles.len();
        roles.push(summary);
        queue_deferred(&mut deferred, index, role, record, defer, &mut clock.now);
    }
    prompt::deliver_all(
        &dir,
        deferred,
        &mut roles,
        pacing.prompt_delay,
        &mut clock.now,
        &mut clock.pause,
        send_prompt,
    )?;
    Ok(json!({"team_dir":dir,"roles":roles}))
}
fn start_error(
    dir: &Path,
    role: &str,
    roles: &[Value],
    error: Box<dyn std::error::Error>,
) -> String {
    let launched: Vec<_> = roles.iter().filter_map(|r| r["role"].as_str()).collect();
    format!(
        "team {} role {role} start failed (already launched: [{}]): {error}",
        dir.display(),
        launched.join(", ")
    )
}
fn queue_deferred(
    deferred: &mut Vec<prompt::Deferred>,
    index: usize,
    role: &Role,
    record: Record,
    defer: bool,
    now: &mut impl FnMut() -> Instant,
) {
    if defer
        && record.accepted == Some(true)
        && let Some(text) = role.initial_prompt.as_ref()
    {
        deferred.push(prompt::Deferred {
            index,
            role: role.role.clone(),
            record,
            prompt: text.clone(),
            launched_at: now(),
        });
    }
}
fn stagger_antigravity(
    agent: &AgentKind,
    started: &mut bool,
    gap: Duration,
    pause: &mut impl FnMut(Duration),
) {
    if *agent != AgentKind::Antigravity {
        return;
    }
    if *started && !gap.is_zero() {
        pause(gap);
    }
    *started = true;
}
pub(super) fn antigravity_stagger() -> Duration {
    parse_stagger(std::env::var(ANTIGRAVITY_START_STAGGER_ENV).ok().as_deref())
}
fn parse_stagger(raw: Option<&str>) -> Duration {
    parse_ms(raw, DEFAULT_ANTIGRAVITY_START_STAGGER_MS)
}
/// Start one role; the dispatcher's returned placement is shared with later roles.
fn start_member(
    team: &Team,
    role: &Role,
    dir: &Path,
    shared: &mut Shared,
    defer_initial_prompt: bool,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<(Value, Record)> {
    let record = start_role(team, role, dir, shared, defer_initial_prompt, launch)?;
    if role.role == team.dispatcher {
        *shared = team.shared(&record)?;
    }
    let mut summary = json!({"role":role.role,"feedback_instance":record.config.feedback_instance,
        "handle":record.handle,"accepted":record.accepted,
        "process_verified":record.process_verified,"phase":record.phase});
    if let Some(error) = &record.request_error {
        summary["request_error"] = json!(error);
    }
    Ok((summary, record))
}
fn create(team: &Team, state: &Path) -> Result<PathBuf> {
    crate::config::absolute(state)?;
    let parent = state.join("teams");
    model::private_dir(&parent)?;
    let dir = parent.join(&team.team);
    new_dir(&dir).map_err(|e| format!("team directory exists or is unusable: {e}"))?;
    model::write_new(&dir.join("team.json"), &serde_json::to_vec_pretty(team)?)?;
    new_dir(&dir.join("roles"))?;
    Ok(dir)
}
fn start_role(
    team: &Team,
    role: &Role,
    dir: &Path,
    shared: &Shared,
    defer_initial_prompt: bool,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<Record> {
    let root = role_dir(dir, &role.role);
    new_dir(&root)?;
    let context = feedback::register(&team.feedback_registry, team.registration(role))?;
    model::write_new(
        &root.join("context.json"),
        &serde_json::to_vec_pretty(&context)?,
    )?;
    let mut config = team.launch_config(role, dir, Some(&context.instance), shared)?;
    config.defer_initial_prompt = defer_initial_prompt;
    if let Some(policy) = &role.tool_policy {
        config.tool_guard = Some(crate::tool_policy::prepare(
            &config, policy, &root, &context,
        )?);
    }
    launch(config, &launch_root(dir, &role.role))
}
/// Re-check every role's static launch config and configured versions before any team directory
/// or container resource exists, so edited configs or disk upgrades never half-start a team.
pub fn preflight(team: &Team, version: &mut impl FnMut(&Path) -> Result<String>) -> Result<()> {
    team.validate_for_launch()?;
    let mut cache = std::collections::BTreeMap::<PathBuf, String>::new();
    let runtime = cached_version(&mut cache, &team.runtime_binary, version)?;
    if runtime != team.runtime_version {
        return Err(format!(
            "runtime version changed since team generate: configured {}, actual {runtime}; nothing started",
            team.runtime_version
        )
        .into());
    }
    for role in team.ordered() {
        let actual = cached_version(&mut cache, &role.agent_executable, version).map_err(|e| {
            format!(
                "role {} Agent version unavailable: {e}; nothing started",
                role.role
            )
        })?;
        if actual != role.agent_version {
            return Err(format!(
                "role {} Agent version changed since team generate: configured {}, actual {actual}; nothing started",
                role.role, role.agent_version
            )
            .into());
        }
    }
    Ok(())
}
fn cached_version(
    cache: &mut std::collections::BTreeMap<PathBuf, String>,
    binary: &Path,
    version: &mut impl FnMut(&Path) -> Result<String>,
) -> Result<String> {
    if let Some(found) = cache.get(binary) {
        return Ok(found.clone());
    }
    let actual = version(binary)?;
    cache.insert(binary.to_path_buf(), actual.clone());
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stagger_uses_default_valid_override_and_zero_disable() {
        assert_eq!(
            parse_stagger(None),
            Duration::from_millis(DEFAULT_ANTIGRAVITY_START_STAGGER_MS)
        );
        assert_eq!(
            parse_stagger(Some("not-a-number")),
            Duration::from_millis(DEFAULT_ANTIGRAVITY_START_STAGGER_MS)
        );
        assert_eq!(parse_stagger(Some("0")), Duration::ZERO);
        assert_eq!(parse_stagger(Some("750")), Duration::from_millis(750));
        let _ = antigravity_stagger();
    }

    #[test]
    fn stagger_pauses_only_before_later_antigravity_roles() {
        let mut pauses = Vec::new();
        let mut started = false;
        let gap = Duration::from_millis(1500);
        stagger_antigravity(&AgentKind::Codex, &mut started, gap, &mut |d| {
            pauses.push(d)
        });
        stagger_antigravity(&AgentKind::Antigravity, &mut started, gap, &mut |d| {
            pauses.push(d)
        });
        stagger_antigravity(&AgentKind::Claude, &mut started, gap, &mut |d| {
            pauses.push(d)
        });
        stagger_antigravity(&AgentKind::Antigravity, &mut started, gap, &mut |d| {
            pauses.push(d)
        });
        stagger_antigravity(&AgentKind::Antigravity, &mut started, gap, &mut |d| {
            pauses.push(d)
        });
        assert_eq!(pauses, vec![gap, gap]);
        let mut zero_pauses = Vec::new();
        let mut zero_started = false;
        stagger_antigravity(
            &AgentKind::Antigravity,
            &mut zero_started,
            Duration::ZERO,
            &mut |d| zero_pauses.push(d),
        );
        stagger_antigravity(
            &AgentKind::Antigravity,
            &mut zero_started,
            Duration::ZERO,
            &mut |d| zero_pauses.push(d),
        );
        assert!(zero_pauses.is_empty());
    }
}
