//! Thin team entries over existing launch (#2), feedback registration (#4) and
//! message binding (#9). One team directory per start; never reused or overwritten.
mod constraint;
mod generate;
mod prompt;
mod tabs;
use crate::{
    Result,
    config::{AgentKind, Config, Host, Runtime},
    feedback::{self, Context, Evidence, Registration, model},
    message::{self, Binding, Peer, Transport},
    record::Record,
};
pub use constraint::update_constraint;
pub use prompt::ANTIGRAVITY_PROMPT_DELAY_ENV;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
pub use tabs::rename_tabs;

/// Launch stagger between consecutive Antigravity roles in ms (`0` disables).
pub const ANTIGRAVITY_START_STAGGER_ENV: &str = "CREWMOOR_ANTIGRAVITY_START_STAGGER_MS";
const DEFAULT_ANTIGRAVITY_START_STAGGER_MS: u64 = 2_000;

/// Timing controls for Antigravity launches in `team start`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AntigravityPacing {
    pub start_stagger: Duration,
    pub prompt_delay: Duration,
}
/// Clock and pause hooks for `start_with_pacing` so tests run with zero wall-clock sleep.
pub struct Clock<N, P> {
    pub now: N,
    pub pause: P,
}

/// Team configuration; `runtime` is declared once and roles cannot override it.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Team {
    pub team: String,
    pub task: String,
    pub runtime: Runtime,
    pub runtime_binary: PathBuf,
    pub runtime_version: String,
    pub host: Option<Host>,
    /// Existing App/core target file (`app::Binding`); core teams only.
    pub app_target: Option<PathBuf>,
    pub feedback_registry: PathBuf,
    pub evidence: Evidence,
    pub dispatcher: String,
    /// TUI team workspace label; defaults to the team name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_label: Option<String>,
    pub roles: Vec<Role>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub role: String,
    pub cwd: PathBuf,
    pub agent: AgentKind,
    pub agent_executable: PathBuf,
    pub agent_version: String,
    #[serde(default)]
    pub agent_args: Vec<String>,
    pub initial_prompt: Option<String>,
    /// Original text included in every envelope addressed to this role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_constraint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_policy: Option<crate::tool_policy::Policy>,
    /// App tab for this role only (core teams); overrides the app_target `tab_id`.
    pub tab_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode: Option<crate::opencode::Options>,
    /// Role tab label (`<role> · <agent>` by default) for TUI tabs/panes and core App tabs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Explicitly pass native session-only folder trust for `cwd` (Antigravity/Codex).
    #[serde(default, skip_serializing_if = "crate::config::is_false")]
    pub trust_cwd: bool,
}
/// Placement the dispatcher's launch returns for the later roles of the same team.
#[derive(Default)]
struct Shared {
    workspace: Option<String>,
    project: Option<crate::project::Project>,
}
impl Team {
    pub fn validate(&self) -> Result<()> {
        self.validate_schema()?;
        self.validate_tool_policies()
    }
    /// Pure structural validation (no external checker subprocess); safe for `stop`/`bind`.
    pub(crate) fn validate_schema(&self) -> Result<()> {
        crate::config::name(&self.team)?;
        model::identifier(&self.task)?;
        crate::config::absolute(&self.feedback_registry)?;
        self.validate_target()?;
        self.validate_role_schemas()?;
        self.validate_tabs()?;
        let mut names: Vec<_> = self.roles.iter().map(|r| r.role.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        if names.len() != self.roles.len() || names.len() < 2 {
            return Err("team needs at least two distinct roles".into());
        }
        self.role(&self.dispatcher).map(|_| ())
    }
    fn validate_tool_policies(&self) -> Result<()> {
        for role in &self.roles {
            if let Some(policy) = &role.tool_policy {
                policy.validate_role(&role.agent, &role.agent_args, &role.cwd)?;
            }
        }
        Ok(())
    }
    /// TUI teams use an existing host; core teams use an existing App/core target.
    fn validate_target(&self) -> Result<()> {
        match (&self.runtime, &self.host, &self.app_target) {
            (Runtime::Tui, Some(host), None) => host
                .workspace_id
                .as_deref()
                .map_or(Ok(()), crate::config::native_id),
            (Runtime::Core, None, Some(path)) => crate::config::absolute(path),
            (Runtime::Tui, _, _) => Err("runtime=tui team needs host and no app_target".into()),
            (Runtime::Core, _, _) => Err("runtime=core team needs app_target and no host".into()),
        }
    }
    /// Role names become path components; validate names and reminders before any write.
    fn validate_role_schemas(&self) -> Result<()> {
        for role in &self.roles {
            crate::config::name(&role.role)?;
            message::validate_constraint(role.message_constraint.as_deref())?;
            if role.trust_cwd {
                crate::config::validate_trust_cwd(&role.agent, &role.agent_args, &role.cwd)?;
            }
        }
        crate::config::name(&self.dispatcher)
    }
    /// Per-role tabs place core terminals in the existing App only; workspace_label is TUI-only.
    fn validate_tabs(&self) -> Result<()> {
        if self.runtime != Runtime::Core && self.roles.iter().any(|r| r.tab_id.is_some()) {
            return Err("role tab_id needs runtime=core".into());
        }
        if self.runtime != Runtime::Tui && self.workspace_label.is_some() {
            return Err("workspace_label needs runtime=tui".into());
        }
        let labels = self.roles.iter().filter_map(|r| r.label.as_ref());
        for label in labels.chain(&self.workspace_label) {
            crate::config::label(label)?;
        }
        Ok(())
    }
    /// The App target with this role's tab; the target must name its space.
    fn role_app(&self, role: &Role) -> Result<Option<crate::app::Binding>> {
        if role.tab_id.is_none() {
            return Ok(None);
        }
        let target = self.app()?;
        self.role_app_from(&target, role)
    }
    fn role_app_from(
        &self,
        target: &crate::app::Binding,
        role: &Role,
    ) -> Result<Option<crate::app::Binding>> {
        let Some(tab) = &role.tab_id else {
            return Ok(None);
        };
        let mut app = target.clone();
        if app.space_id.is_none() {
            return Err("role tab_id needs space_id and tab_id in app_target".into());
        }
        app.tab_id = Some(tab.clone());
        app.validate(&self.runtime)?;
        Ok(Some(app))
    }
    /// Check every effective explicit placement before any write. Tabs may be new;
    /// the selected space must exist. Project placement keeps native adoption.
    fn check_placement(
        &self,
        layout: &mut impl FnMut(&crate::app::Binding) -> Result<Value>,
    ) -> Result<()> {
        if self.runtime != Runtime::Core {
            return Ok(());
        }
        let target = self.app()?;
        let mut apps = Vec::new();
        for role in &self.roles {
            apps.push(
                self.role_app_from(&target, role)?
                    .unwrap_or_else(|| target.clone()),
            );
        }
        if target.space_id.is_none() {
            return Ok(());
        }
        let doc = layout(&target)?;
        for app in &apps {
            crate::app::existing_layout(app, &doc)?;
        }
        Ok(())
    }
    pub fn role(&self, name: &str) -> Result<&Role> {
        self.roles
            .iter()
            .find(|r| r.role == name)
            .ok_or_else(|| format!("role {name} is not in this team").into())
    }
    /// Dispatcher first, so workers are never launched without it.
    fn ordered(&self) -> Vec<&Role> {
        let mut list: Vec<_> = self.roles.iter().collect();
        list.sort_by_key(|r| r.role != self.dispatcher);
        list
    }
    fn host(&self) -> Result<&Host> {
        self.host.as_ref().ok_or_else(|| "team host missing".into())
    }
    fn app(&self) -> Result<crate::app::Binding> {
        let path = self.app_target.as_ref().ok_or("team app_target missing")?;
        let app: crate::app::Binding = toml::from_str(&fs::read_to_string(path)?)?;
        app.validate(&self.runtime)?;
        Ok(app)
    }
    /// An App record binds `<store>/<team>.json`; each role keeps its own store.
    fn store(&self, role: &Role, dir: &Path) -> PathBuf {
        match self.runtime {
            Runtime::Tui => dir.into(),
            Runtime::Core => role_dir(dir, &role.role),
        }
    }
    fn launch_config(
        &self,
        role: &Role,
        dir: &Path,
        instance: Option<&str>,
        shared: &Shared,
    ) -> Result<Config> {
        let app = self.role_app(role)?;
        let app_target = app.is_none().then(|| self.app_target.clone()).flatten();
        Ok(Config {
            team: self.team.clone(),
            role: role.role.clone(),
            runtime: self.runtime.clone(),
            cwd: role.cwd.clone(),
            store: self.store(role, dir),
            endpoint_dir: None,
            runtime_binary: self.runtime_binary.clone(),
            runtime_version: self.runtime_version.clone(),
            agent: role.agent.clone(),
            agent_executable: role.agent_executable.clone(),
            agent_version: role.agent_version.clone(),
            agent_args: role.agent_args.clone(),
            app,
            app_target,
            host: self.host.clone(),
            feedback_instance: instance.map(String::from),
            initial_prompt: role.initial_prompt.clone(),
            opencode: role.opencode.clone(),
            feedback_registry: Some(self.feedback_registry.clone()),
            tool_guard: None,
            workspace_label: self.workspace_label.clone(),
            label: role.label.clone(),
            team_workspace: shared.workspace.clone(),
            team_project: shared.project.clone(),
            trust_cwd: role.trust_cwd,
            defer_initial_prompt: false,
        })
    }
    /// After the dispatcher starts: its new TUI workspace, or its auto-placed core
    /// project, hosts every later role. External or explicit placement needs nothing.
    fn shared(&self, record: &Record) -> Result<Shared> {
        let mut shared = Shared::default();
        match self.runtime {
            Runtime::Tui if self.host()?.workspace_id.is_none() => {
                let id = record.workspace_id.clone();
                shared.workspace = Some(id.ok_or("dispatcher workspace unknown")?);
            }
            Runtime::Core if self.app()?.space_id.is_none() => {
                let project = record.project.clone();
                shared.project = Some(project.ok_or("dispatcher project unknown")?);
            }
            _ => {}
        }
        Ok(shared)
    }
    fn registration(&self, role: &Role) -> Registration {
        Registration {
            team: self.team.clone(),
            role: role.role.clone(),
            task: self.task.clone(),
            cwd: role.cwd.clone(),
            agent: role.agent.clone(),
            agent_version: role.agent_version.clone(),
            evidence: self.evidence.clone(),
            native_session_id: None,
        }
    }
}
pub fn read(path: &Path) -> Result<Team> {
    Ok(toml::from_str(&fs::read_to_string(path)?)?)
}
fn role_dir(dir: &Path, role: &str) -> PathBuf {
    dir.join("roles").join(role)
}
pub fn launch_root(dir: &Path, role: &str) -> PathBuf {
    role_dir(dir, role).join("launch")
}
fn load(dir: &Path) -> Result<Team> {
    let team: Team = serde_json::from_slice(&fs::read(dir.join("team.json"))?)?;
    team.validate_schema()?;
    Ok(team)
}
fn context(dir: &Path, role: &str) -> Result<Context> {
    Ok(serde_json::from_slice(&fs::read(
        role_dir(dir, role).join("context.json"),
    )?)?)
}
fn new_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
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
    team.validate()?;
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
fn antigravity_stagger() -> Duration {
    parse_stagger(std::env::var(ANTIGRAVITY_START_STAGGER_ENV).ok().as_deref())
}
fn parse_stagger(raw: Option<&str>) -> Duration {
    let ms = raw
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_ANTIGRAVITY_START_STAGGER_MS);
    Duration::from_millis(ms)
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
/// Bind one worker with the dispatcher. Errors if a session is not yet registered.
pub fn bind(dir: &Path, worker: &str, transport: &impl Transport) -> Result<Value> {
    let team = load(dir)?;
    let path = binding_path(&team, dir, worker)?;
    let binding = Binding::bind(message_config(&team, dir, worker)?, transport)?;
    for member in [&binding.dispatcher, &binding.worker] {
        launched(dir, member)?;
    }
    record_binding(&team, &path, &binding)?;
    Ok(
        json!({"binding":path,"dispatcher_session":binding.dispatcher.native_session,
        "worker_session":binding.worker.native_session}),
    )
}
/// The binding, then the worker's reference to it so its Hook callback can forward.
fn record_binding(team: &Team, path: &Path, binding: &Binding) -> Result<()> {
    model::write_new(path, &serde_json::to_vec_pretty(binding)?)?;
    feedback::model::write_binding_ref(
        &team.feedback_registry,
        &binding.worker.context.instance,
        path,
    )
}
fn binding_path(team: &Team, dir: &Path, worker: &str) -> Result<PathBuf> {
    if worker == team.dispatcher {
        return Err("bind a worker role, not the dispatcher".into());
    }
    team.role(worker)?;
    let path = role_dir(dir, worker).join("binding.json");
    if path.exists() {
        return Err("worker binding already exists; never overwritten".into());
    }
    Ok(path)
}
/// Socket, core id and core version for the message binding.
type Endpoint = (PathBuf, Option<String>, Option<String>);
fn endpoint(team: &Team) -> Result<Endpoint> {
    if team.runtime == Runtime::Tui {
        return Ok((team.host()?.socket.clone(), None, None));
    }
    let app = team.app()?;
    // Same version form as the core status check: `hc 0.1.15` reports `0.1.15`.
    let version = team.runtime_version.strip_prefix("hc ");
    let version = version.unwrap_or(&team.runtime_version);
    Ok((app.socket, Some(app.core_id), Some(version.into())))
}
fn message_config(team: &Team, dir: &Path, worker: &str) -> Result<message::Config> {
    let (socket, core_id, core_version) = endpoint(team)?;
    Ok(message::Config {
        runtime: team.runtime.clone(),
        core_id,
        core_version,
        runtime_binary: team.runtime_binary.clone(),
        socket,
        feedback_registry: team.feedback_registry.clone(),
        team_config: Some(dir.join("team.json")),
        worker_constraint: None,
        dispatcher: peer(dir, &team.dispatcher)?,
        worker: peer(dir, worker)?,
    })
}
fn peer(dir: &Path, role: &str) -> Result<Peer> {
    let context = context(dir, role)?;
    let record = Record::load(&launch_root(dir, role))?;
    let argv = (record.config.runtime == Runtime::Core).then(|| crate::core::launch_argv(&record));
    let launch = message::Launch {
        image: record.agent_image.clone(),
        native_image: record.native_image.clone(),
        argv,
    };
    Ok(Peer {
        instance: context.instance,
        handle: record.handle.ok_or("role has no returned pane")?,
        agent_executable: Some(record.config.agent_executable),
        launch: Some(launch),
    })
}
/// The bound pane/process must be exactly what this team directory launched.
fn launched(dir: &Path, member: &message::Member) -> Result<()> {
    let record = Record::load(&launch_root(dir, &member.context.registration.role))?;
    if !same_resource(&record, member) {
        return Err("bound Agent is not the resource launched by this team".into());
    }
    Ok(())
}
/// Core terminals have no pane ids: the launched generation and Agent process identify them.
fn same_resource(record: &Record, member: &message::Member) -> bool {
    if let Some(core) = &member.core {
        return record.created_ms == Some(core.created_ms)
            && record.handle.as_deref() == Some(member.handle.as_str())
            && record
                .agent_process
                .as_ref()
                .is_none_or(|p| p.same_process(&core.process));
    }
    record.terminal_id == member.terminal_id
        && record.workspace_id == member.workspace_id
        && same_agent(record.agent_process.as_ref(), member.process.as_ref())
}
/// The recorded launch process, when known, must still be the bound live process.
fn same_agent(
    recorded: Option<&crate::process::Identity>,
    bound: Option<&crate::process::Identity>,
) -> bool {
    match (recorded, bound) {
        (None, _) => true,
        (Some(recorded), Some(bound)) => recorded.same_process(bound),
        (Some(_), None) => false,
    }
}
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
    revoke_role_tickets(team, dir, role)?;
    let root = launch_root(dir, role);
    if !root.join("record.json").exists() {
        return Ok(json!("not-launched"));
    }
    let record = Record::load(&root)?;
    if ["stopped", "target-stopped-host-retained"].contains(&record.phase.as_str()) {
        return Ok(json!(record.phase));
    }
    let stopped = operate(&root)?;
    Ok(json!(stopped.phase))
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
const USAGE: &str = "usage: crewmoor team generate TEMPLATE [--output NEW_TEAM.toml] | start CONFIG STATE | bind TEAM_DIR WORKER | stop TEAM_DIR | constraint TEAM_DIR ROLE TEXT_FILE | rename-tabs TEAM_DIR";
pub fn cli(args: &[String]) -> Result<()> {
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    if cmd == "generate" {
        return generate::cli(rest);
    }
    let value = match cmd.as_str() {
        "start" => start_cli(rest),
        "bind" => bind_cli(rest),
        "stop" => stop_cli(rest),
        "constraint" => constraint::cli(rest),
        "rename-tabs" => tabs::cli(rest),
        _ => Err(USAGE.into()),
    }?;
    let encoded = serde_json::to_string_pretty(&value)?;
    println!("{encoded}");
    Ok(())
}
fn start_cli(args: &[String]) -> Result<Value> {
    let [config, state] = args else {
        return Err(USAGE.into());
    };
    start_native(config, state)
}
fn bind_cli(args: &[String]) -> Result<Value> {
    let [dir, worker] = args else {
        return Err(USAGE.into());
    };
    let dir = Path::new(dir);
    let result = bind(dir, worker, &message::Native)?;
    if let Ok(team) = load(dir) {
        tabs::best_effort_for_roles(dir, &[&team.dispatcher, worker]);
    }
    Ok(result)
}
fn stop_cli(args: &[String]) -> Result<Value> {
    let [dir] = args else {
        return Err(USAGE.into());
    };
    stop(Path::new(dir), &mut stop_native)
}
/// Re-check every role's configured versions before any team directory or container
/// resource exists, so a disk upgrade after `team generate` never half-starts a team.
pub fn preflight(team: &Team, version: &mut impl FnMut(&Path) -> Result<String>) -> Result<()> {
    team.validate()?;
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
fn start_native(config: &str, state: &str) -> Result<Value> {
    let team = read(Path::new(config))?;
    preflight(&team, &mut crate::native::version)?;
    let mut clock = Clock {
        now: Instant::now,
        pause: std::thread::sleep,
    };
    start_with_pacing(
        team,
        Path::new(state),
        AntigravityPacing {
            start_stagger: antigravity_stagger(),
            prompt_delay: prompt::delay(),
        },
        &mut clock,
        &mut crate::app::layout,
        &mut crate::engine::launch_native,
        &mut prompt::deliver_native,
    )
}
fn stop_native(root: &Path) -> Result<Record> {
    crate::engine::operate("stop", root)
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
