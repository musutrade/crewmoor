use crate::{
    Result,
    config::{AgentKind, Config, Host, Runtime, deserialize_versioned, serialize_schema_version},
    feedback::{Evidence, Registration, model},
    host::{
        HostAdapter,
        spec::{HostConfig, HostTeamConfig, RoleHostPlacement},
    },
    message,
    record::Record,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Launch stagger between consecutive Antigravity roles in ms (`0` disables).
pub const ANTIGRAVITY_START_STAGGER_ENV: &str = "CREWMOOR_ANTIGRAVITY_START_STAGGER_MS";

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
#[derive(Clone, Debug)]
pub struct Team {
    pub schema_version: Option<u32>,
    pub team: String,
    pub task: String,
    pub runtime: Runtime,
    pub runtime_binary: PathBuf,
    pub runtime_version: String,
    pub feedback_registry: PathBuf,
    pub evidence: Evidence,
    pub dispatcher: String,
    /// Nested host-specific team settings (Schema v2).
    pub host_spec: Option<HostTeamConfig>,
    /// Optional one-shot external operator escalation sink (Schema v2).
    pub escalation_sink: Option<crate::escalation::EscalationSinkConfig>,
    pub roles: Vec<Role>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub role: String,
    pub cwd: PathBuf,
    pub agent: AgentKind,
    pub agent_executable: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(default)]
    pub agent_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_prompt: Option<String>,
    /// Original text included in every envelope addressed to this role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_constraint: Option<String>,
    /// Role tab label (`<role> · <agent>` by default) for TUI tabs/panes and core App tabs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Explicitly pass native session-only folder trust for `cwd` (Antigravity/Codex).
    #[serde(default, skip_serializing_if = "crate::config::is_false")]
    pub trust_cwd: bool,
    /// Antigravity-only per-session `AGY_CLI_AUTO_COMPACT_OVERRIDE` value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_override: Option<String>,
    /// Workspace write policy (`read_write` default or `read_only` for audit roles).
    #[serde(
        default,
        skip_serializing_if = "crate::config::WorkspaceMode::is_default"
    )]
    pub workspace_mode: crate::config::WorkspaceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_policy: Option<crate::tool_policy::Policy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode: Option<crate::opencode::Options>,
    /// Nested host-specific placement for this role (Schema v2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_placement: Option<RoleHostPlacement>,
}

impl Role {
    pub fn core_tab_id(&self) -> Option<&str> {
        self.host_placement
            .as_ref()
            .and_then(RoleHostPlacement::core_tab_id)
    }

    pub fn orca_worktree(&self) -> Option<&str> {
        self.host_placement
            .as_ref()
            .and_then(RoleHostPlacement::orca_worktree)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleV1 {
    role: String,
    cwd: PathBuf,
    agent: AgentKind,
    agent_executable: PathBuf,
    #[serde(default)]
    agent_version: Option<String>,
    #[serde(default)]
    agent_args: Vec<String>,
    #[serde(default)]
    initial_prompt: Option<String>,
    #[serde(default)]
    message_constraint: Option<String>,
    #[serde(default)]
    tool_policy: Option<crate::tool_policy::Policy>,
    #[serde(default)]
    tab_id: Option<String>,
    #[serde(default)]
    opencode: Option<crate::opencode::Options>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    trust_cwd: bool,
    #[serde(default)]
    auto_compact_override: Option<String>,
    #[serde(default)]
    workspace_mode: crate::config::WorkspaceMode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TeamV1 {
    #[serde(default)]
    schema_version: Option<u32>,
    team: String,
    task: String,
    runtime: Runtime,
    runtime_binary: PathBuf,
    runtime_version: String,
    #[serde(default)]
    host: Option<Host>,
    #[serde(default)]
    app_target: Option<PathBuf>,
    feedback_registry: PathBuf,
    evidence: Evidence,
    dispatcher: String,
    #[serde(default)]
    workspace_label: Option<String>,
    roles: Vec<RoleV1>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TeamV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schema_version: Option<u32>,
    team: String,
    task: String,
    runtime: Runtime,
    runtime_binary: PathBuf,
    runtime_version: String,
    feedback_registry: PathBuf,
    evidence: Evidence,
    dispatcher: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_spec: Option<HostTeamConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    escalation_sink: Option<crate::escalation::EscalationSinkConfig>,
    roles: Vec<Role>,
}

fn team_host_spec_from_v1(
    host: Option<Host>,
    workspace_label: Option<String>,
    app_target: Option<PathBuf>,
) -> std::result::Result<Option<HostTeamConfig>, String> {
    let has_tui = host.is_some() || workspace_label.is_some();
    let has_core = app_target.is_some();
    if has_tui && has_core {
        return Err(
            "team cannot configure both TUI host/workspace_label and Core app_target".into(),
        );
    }
    if has_tui {
        return Ok(Some(HostTeamConfig::HerdrTui {
            host,
            workspace_label,
        }));
    }
    if has_core {
        return Ok(Some(HostTeamConfig::HerdrCore { app_target }));
    }
    Ok(None)
}

fn role_from_v1(v1: RoleV1) -> Role {
    let host_placement = v1.tab_id.map(|tab_id| RoleHostPlacement::HerdrCore {
        tab_id: Some(tab_id),
    });
    Role {
        role: v1.role,
        cwd: v1.cwd,
        agent: v1.agent,
        agent_executable: v1.agent_executable,
        agent_version: v1.agent_version,
        agent_args: v1.agent_args,
        initial_prompt: v1.initial_prompt,
        message_constraint: v1.message_constraint,
        label: v1.label,
        trust_cwd: v1.trust_cwd,
        auto_compact_override: v1.auto_compact_override,
        workspace_mode: v1.workspace_mode,
        tool_policy: v1.tool_policy,
        opencode: v1.opencode,
        host_placement,
    }
}

fn team_from_v1(v1: TeamV1) -> std::result::Result<Team, String> {
    if v1.runtime == Runtime::Orca {
        return Err("runtime=orca team requires schema_version = 2".into());
    }
    let host_spec = team_host_spec_from_v1(v1.host, v1.workspace_label, v1.app_target)?;
    let roles = v1.roles.into_iter().map(role_from_v1).collect();
    Ok(Team {
        schema_version: v1.schema_version,
        team: v1.team,
        task: v1.task,
        runtime: v1.runtime,
        runtime_binary: v1.runtime_binary,
        runtime_version: v1.runtime_version,
        feedback_registry: v1.feedback_registry,
        evidence: v1.evidence,
        dispatcher: v1.dispatcher,
        host_spec,
        escalation_sink: None,
        roles,
    })
}

fn team_from_v2(v2: TeamV2) -> std::result::Result<Team, String> {
    Ok(Team {
        schema_version: v2.schema_version,
        team: v2.team,
        task: v2.task,
        runtime: v2.runtime,
        runtime_binary: v2.runtime_binary,
        runtime_version: v2.runtime_version,
        feedback_registry: v2.feedback_registry,
        evidence: v2.evidence,
        dispatcher: v2.dispatcher,
        host_spec: v2.host_spec,
        escalation_sink: v2.escalation_sink,
        roles: v2.roles,
    })
}

impl Serialize for Team {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let wire = TeamV2 {
            schema_version: serialize_schema_version(self.schema_version),
            team: self.team.clone(),
            task: self.task.clone(),
            runtime: self.runtime.clone(),
            runtime_binary: self.runtime_binary.clone(),
            runtime_version: self.runtime_version.clone(),
            feedback_registry: self.feedback_registry.clone(),
            evidence: self.evidence.clone(),
            dispatcher: self.dispatcher.clone(),
            host_spec: self.host_spec.clone(),
            escalation_sink: self.escalation_sink.clone(),
            roles: self.roles.clone(),
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Team {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserialize_versioned(deserializer, "team", team_from_v1, team_from_v2)
    }
}

/// Placement the dispatcher's launch returns for the later roles of the same team.
#[derive(Default)]
pub struct Shared {
    pub workspace: Option<String>,
    pub project: Option<crate::project::Project>,
}

impl Team {
    pub fn adapter(&self) -> HostAdapter {
        HostAdapter::for_runtime(&self.runtime)
    }

    pub fn tui_host(&self) -> Option<&Host> {
        self.host_spec.as_ref().and_then(HostTeamConfig::tui_host)
    }

    pub fn tui_workspace_label(&self) -> Option<&str> {
        self.host_spec
            .as_ref()
            .and_then(HostTeamConfig::tui_workspace_label)
    }

    pub fn core_app_target(&self) -> Option<&PathBuf> {
        self.host_spec
            .as_ref()
            .and_then(HostTeamConfig::core_app_target)
    }

    pub fn orca_spec(&self) -> Option<(&str, Option<&str>)> {
        self.host_spec.as_ref().and_then(HostTeamConfig::orca_spec)
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_schema()?;
        self.validate_tool_policies()
    }

    /// Full pre-launch static check shared by `team generate`, `team::preflight` and `team::start`.
    pub(super) fn validate_for_launch(&self) -> Result<()> {
        self.validate()?;
        self.validate_launches()
    }

    fn validate_launches(&self) -> Result<()> {
        for role in self.ordered() {
            self.validate_role_launch(role)
                .map_err(|error| format!("role {} launch config invalid: {error}", role.role))?;
        }
        Ok(())
    }

    fn validate_role_launch(&self, role: &Role) -> Result<()> {
        let mut config =
            self.launch_config(role, &self.feedback_registry, None, &Shared::default())?;
        config.resolve_target()?;
        config.validate()
    }

    /// Pure structural validation (no external checker subprocess); safe for `stop`/`bind`.
    pub(crate) fn validate_schema(&self) -> Result<()> {
        crate::config::validate_schema_version(self.schema_version, "team")?;
        crate::config::name(&self.team)?;
        model::identifier(&self.task)?;
        crate::config::absolute(&self.feedback_registry)?;
        self.adapter().validate_team(self)?;
        if let Some(sink) = &self.escalation_sink {
            sink.validate()?;
        }
        self.validate_role_schemas()?;
        self.validate_labels()?;
        self.role(&self.dispatcher).map(|_| ())
    }

    fn validate_tool_policies(&self) -> Result<()> {
        for role in &self.roles {
            if let Some(policy) = &role.tool_policy {
                policy
                    .validate_role(&role.agent, &role.agent_args, &role.cwd)
                    .map_err(|error| format!("role {} tool policy invalid: {error}", role.role))?;
            }
        }
        Ok(())
    }

    /// Role names become path components; validate names and reminders before any write.
    fn validate_role_schemas(&self) -> Result<()> {
        for role in &self.roles {
            validate_role_schema(role)?;
        }
        crate::config::name(&self.dispatcher)
    }

    fn validate_labels(&self) -> Result<()> {
        for role in &self.roles {
            if let Some(label) = &role.label {
                crate::config::label(label)
                    .map_err(|error| format!("role {} label invalid: {error}", role.role))?;
            }
        }
        if let Some(label) = self.tui_workspace_label() {
            crate::config::label(label)
                .map_err(|error| format!("workspace_label invalid: {error}"))?;
        }
        Ok(())
    }

    /// The App target with this role's tab; the target must name its space.
    pub(crate) fn role_app(&self, role: &Role) -> Result<Option<crate::app::Binding>> {
        if role.core_tab_id().is_none() {
            return Ok(None);
        }
        let target = self.app()?;
        self.role_app_from(&target, role)
    }

    pub(crate) fn role_app_from(
        &self,
        target: &crate::app::Binding,
        role: &Role,
    ) -> Result<Option<crate::app::Binding>> {
        let Some(tab) = role.core_tab_id() else {
            return Ok(None);
        };
        let mut app = target.clone();
        if app.space_id.is_none() {
            return Err("role tab_id needs space_id and tab_id in app_target".into());
        }
        app.tab_id = Some(tab.to_owned());
        app.validate(&self.runtime)?;
        Ok(Some(app))
    }

    /// Check every effective explicit placement before any write. Tabs may be new;
    /// the selected space must exist. Project placement keeps native adoption.
    pub(super) fn check_placement(
        &self,
        layout: &mut impl FnMut(&crate::app::Binding) -> Result<Value>,
    ) -> Result<()> {
        self.adapter().check_team_placement(self, layout)
    }

    pub fn role(&self, name: &str) -> Result<&Role> {
        self.roles
            .iter()
            .find(|r| r.role == name)
            .ok_or_else(|| format!("role {name} is not in this team").into())
    }

    /// Dispatcher first, so workers are never launched without it.
    pub(super) fn ordered(&self) -> Vec<&Role> {
        let mut list: Vec<_> = self.roles.iter().collect();
        list.sort_by_key(|r| r.role != self.dispatcher);
        list
    }

    /// Workers first, dispatcher last — verified stop order so workers drain before dispatcher exits.
    pub(super) fn stop_ordered(&self) -> Result<Vec<&Role>> {
        let mut keyed: Vec<(u8, &Role)> = Vec::with_capacity(self.roles.len());
        for role in &self.roles {
            let prio =
                crate::authority::runtime::stop_order_priority(role.role == self.dispatcher)?;
            keyed.push((prio, role));
        }
        keyed.sort_by_key(|(prio, _)| *prio);
        Ok(keyed.into_iter().map(|(_, role)| role).collect())
    }

    pub(crate) fn host(&self) -> Result<&Host> {
        self.tui_host().ok_or_else(|| "team host missing".into())
    }

    pub(crate) fn app(&self) -> Result<crate::app::Binding> {
        let path = self.core_app_target().ok_or("team app_target missing")?;
        crate::app::Binding::load(path, &self.runtime)
    }

    fn store(&self, role: &Role, dir: &Path) -> PathBuf {
        self.adapter().role_store_dir(dir, &role.role)
    }

    fn role_host_config(&self, role: &Role, shared: &Shared) -> Result<Option<HostConfig>> {
        self.adapter().build_role_host_config(self, role, shared)
    }

    pub(super) fn launch_config(
        &self,
        role: &Role,
        dir: &Path,
        instance: Option<&str>,
        shared: &Shared,
    ) -> Result<Config> {
        let host_spec = self.role_host_config(role, shared)?;
        let cwd = role.cwd.canonicalize().unwrap_or_else(|_| role.cwd.clone());
        Ok(Config {
            schema_version: Some(crate::config::CURRENT_SCHEMA_VERSION),
            team: self.team.clone(),
            role: role.role.clone(),
            runtime: self.runtime.clone(),
            cwd,
            store: self.store(role, dir),
            endpoint_dir: None,
            runtime_binary: self.runtime_binary.clone(),
            runtime_version: self.runtime_version.clone(),
            agent: role.agent.clone(),
            agent_executable: role.agent_executable.clone(),
            agent_version: role.agent_version.clone(),
            agent_args: role.agent_args.clone(),
            feedback_instance: instance.map(String::from),
            initial_prompt: role.initial_prompt.clone(),
            opencode: role.opencode.clone(),
            feedback_registry: Some(self.feedback_registry.clone()),
            tool_guard: None,
            label: role.label.clone(),
            trust_cwd: role.trust_cwd,
            defer_initial_prompt: false,
            auto_compact_override: role.auto_compact_override.clone(),
            host_spec,
        })
    }

    /// After the dispatcher starts: its new TUI workspace, or its auto-placed core
    /// project, hosts every later role. External or explicit placement needs nothing.
    pub(super) fn shared(&self, record: &Record) -> Result<Shared> {
        self.adapter().shared_placement(self, record)
    }

    pub(super) fn registration(
        &self,
        role: &Role,
        observed_agent_version: Option<String>,
    ) -> Registration {
        Registration {
            team: self.team.clone(),
            role: role.role.clone(),
            task: self.task.clone(),
            cwd: role.cwd.clone(),
            agent: role.agent.clone(),
            agent_version: observed_agent_version,
            evidence: self.evidence.clone(),
            native_session_id: None,
        }
    }
}

fn validate_role_schema(role: &Role) -> Result<()> {
    crate::config::name(&role.role)
        .map_err(|error| format!("role {:?} name invalid: {error}", role.role))?;
    message::validate_constraint(role.message_constraint.as_deref())
        .map_err(|error| format!("role {} message_constraint invalid: {error}", role.role))?;
    validate_role_agent_flags(role)
}

fn validate_role_agent_flags(role: &Role) -> Result<()> {
    if role.trust_cwd {
        crate::config::validate_trust_cwd(&role.agent, &role.agent_args, &role.cwd)
            .map_err(|error| format!("role {} trust_cwd invalid: {error}", role.role))?;
    }
    if let Some(value) = &role.auto_compact_override {
        crate::config::validate_auto_compact_override(&role.agent, value).map_err(|error| {
            format!("role {} auto_compact_override invalid: {error}", role.role)
        })?;
    }
    Ok(())
}
