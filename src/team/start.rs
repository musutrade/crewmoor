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

/// Pre-launch CLI `--version` observations keyed by canonical Agent binary path.
pub type ObservedVersions = std::collections::BTreeMap<PathBuf, Option<String>>;

pub(super) struct StartOptions<'a> {
    pub(super) pacing: AntigravityPacing,
    pub(super) observed: Option<&'a ObservedVersions>,
}

/// Observe each distinct resolved Agent binary's `--version` once before launch.
pub fn observe_agent_versions(
    team: &Team,
    probe: &mut impl FnMut(&Path) -> Option<String>,
) -> ObservedVersions {
    let mut observed = ObservedVersions::new();
    for role in team.ordered() {
        let Ok(resolved) = role.agent_executable.canonicalize() else {
            continue;
        };
        observed
            .entry(resolved.clone())
            .or_insert_with(|| probe(&resolved));
    }
    observed
}

pub(super) fn observed_for(observed: &ObservedVersions, executable: &Path) -> Option<String> {
    let resolved = executable.canonicalize().ok()?;
    observed.get(&resolved).cloned().flatten()
}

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
    start_with_observed(
        team,
        state,
        StartOptions {
            pacing,
            observed: None,
        },
        clock,
        layout,
        launch,
        send_prompt,
    )
}
pub(super) fn start_with_observed<N, P>(
    team: Team,
    state: &Path,
    options: StartOptions<'_>,
    clock: &mut Clock<N, P>,
    layout: &mut impl FnMut(&crate::app::Binding) -> Result<Value>,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
    send_prompt: &mut impl FnMut(&Record, &str) -> Result<()>,
) -> Result<Value>
where
    N: FnMut() -> Instant,
    P: FnMut(Duration),
{
    let dir = prepare_team_dir(&team, state, layout)?;
    let observed = resolve_observed(&team, options.observed);
    let (mut roles, deferred) =
        launch_all_roles(&team, &dir, options.pacing, &observed, clock, launch)?;
    prompt::deliver_all(
        &dir,
        deferred,
        &mut roles,
        options.pacing.prompt_delay,
        &mut clock.now,
        &mut clock.pause,
        send_prompt,
    )?;
    Ok(json!({"team_dir":dir,"roles":roles}))
}
fn prepare_team_dir(
    team: &Team,
    state: &Path,
    layout: &mut impl FnMut(&crate::app::Binding) -> Result<Value>,
) -> Result<PathBuf> {
    team.validate_for_launch()?;
    team.check_placement(layout)?;
    create(team, state)
}
fn resolve_observed<'a>(
    team: &Team,
    observed: Option<&'a ObservedVersions>,
) -> std::borrow::Cow<'a, ObservedVersions> {
    match observed {
        Some(observed) => std::borrow::Cow::Borrowed(observed),
        None => std::borrow::Cow::Owned(observe_agent_versions(
            team,
            &mut crate::native::observe_agent_version,
        )),
    }
}
fn launch_all_roles<N, P>(
    team: &Team,
    dir: &Path,
    pacing: AntigravityPacing,
    observed_map: &ObservedVersions,
    clock: &mut Clock<N, P>,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<(Vec<Value>, Vec<prompt::Deferred>)>
where
    N: FnMut() -> Instant,
    P: FnMut(Duration),
{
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
        let observed = observed_for(observed_map, &role.agent_executable);
        let (summary, record) = start_member(team, role, dir, &mut shared, observed, defer, launch)
            .map_err(|e| start_error(dir, &role.role, &roles, e))?;
        let index = roles.len();
        roles.push(summary);
        queue_deferred(&mut deferred, index, role, record, defer, &mut clock.now);
    }
    Ok((roles, deferred))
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
    observed: Option<String>,
    defer_initial_prompt: bool,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<(Value, Record)> {
    let record = start_role(
        team,
        role,
        dir,
        shared,
        observed,
        defer_initial_prompt,
        launch,
    )?;
    if role.role == team.dispatcher {
        *shared = team.shared(&record)?;
    }
    let summary = role_summary(&role.role, &record);
    Ok((summary, record))
}
pub(super) fn role_summary(role: &str, record: &Record) -> Value {
    let mut summary = json!({"role":role,"feedback_instance":record.config.feedback_instance,
        "handle":record.handle,"accepted":record.accepted,
        "process_verified":record.process_verified,"phase":record.phase});
    if let Some(error) = &record.request_error {
        summary["request_error"] = json!(error);
    }
    if record.config.codex_defers_prompt() {
        summary["initial_prompt_delivery"] = json!("deferred-until-bind");
    }
    summary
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
    observed: Option<String>,
    defer_initial_prompt: bool,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<Record> {
    let root = role_dir(dir, &role.role);
    new_dir(&root)?;
    start_role_in_dir(
        team,
        role,
        dir,
        shared,
        observed,
        defer_initial_prompt,
        launch,
    )
}
pub(super) fn start_role_in_dir(
    team: &Team,
    role: &Role,
    dir: &Path,
    shared: &Shared,
    observed: Option<String>,
    defer_initial_prompt: bool,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<Record> {
    let root = role_dir(dir, &role.role);
    let context = register_role_in_dir(team, role, &root, observed.clone())?;
    let config = role_launch_config(
        team,
        role,
        dir,
        &root,
        &context,
        shared,
        defer_initial_prompt,
    )?;
    let mut record = launch(config, &launch_root(dir, &role.role))?;
    record_observed_version(&mut record, observed)?;
    Ok(record)
}
fn register_role_in_dir(
    team: &Team,
    role: &Role,
    root: &Path,
    observed: Option<String>,
) -> Result<feedback::Context> {
    let context = feedback::register(&team.feedback_registry, team.registration(role, observed))?;
    let bytes = serde_json::to_vec_pretty(&context)?;
    model::write_new(&root.join("context.json"), &bytes)?;
    Ok(context)
}
fn role_launch_config(
    team: &Team,
    role: &Role,
    dir: &Path,
    root: &Path,
    context: &feedback::Context,
    shared: &Shared,
    defer_initial_prompt: bool,
) -> Result<Config> {
    let mut config = team.launch_config(role, dir, Some(&context.instance), shared)?;
    config.defer_initial_prompt = defer_initial_prompt;
    if let Some(policy) = &role.tool_policy {
        config.tool_guard = Some(crate::tool_policy::prepare(&config, policy, root, context)?);
    }
    if config.codex_defers_prompt() {
        config.defer_initial_prompt = true;
    }
    Ok(config)
}
fn record_observed_version(record: &mut Record, observed: Option<String>) -> Result<()> {
    if record.observed_agent_cli_version.is_none()
        && let Some(version) = observed
    {
        let _lock = record.lock()?;
        record.observed_agent_cli_version = Some(version);
        record.save()?;
    }
    Ok(())
}
/// Re-check every role's static launch config and configured runtime version before any team
/// directory or container resource exists, so edited configs or runtime upgrades never half-start.
pub fn preflight(team: &Team, version: &mut impl FnMut(&Path) -> Result<String>) -> Result<()> {
    team.validate_for_launch()?;
    let runtime = version(&team.runtime_binary)?;
    if runtime != team.runtime_version {
        return Err(format!(
            "runtime version changed since team generate: configured {}, actual {runtime}; nothing started",
            team.runtime_version
        )
        .into());
    }
    Ok(())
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
