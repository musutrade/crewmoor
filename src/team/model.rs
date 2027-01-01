use super::role_dir;
use crate::{
    Result,
    config::{AgentKind, Config, Host, Runtime},
    feedback::{Evidence, Registration, model},
    message,
    record::Record,
};
use serde::{Deserialize, Serialize};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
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
    /// Antigravity-only per-session `AGY_CLI_AUTO_COMPACT_OVERRIDE` value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_override: Option<String>,
    /// Workspace write policy (`read_write` default or `read_only` for audit roles).
    #[serde(
        default,
        skip_serializing_if = "crate::config::WorkspaceMode::is_default"
    )]
    pub workspace_mode: crate::config::WorkspaceMode,
}
/// Placement the dispatcher's launch returns for the later roles of the same team.
#[derive(Default)]
pub(super) struct Shared {
    pub(super) workspace: Option<String>,
    pub(super) project: Option<crate::project::Project>,
}
impl Team {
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
        // A validation-only copy: no instance is invented and no store is created.
        // The future team-start STATE is not a generation input; only absoluteness matters here.
        let mut config =
            self.launch_config(role, &self.feedback_registry, None, &Shared::default())?;
        config.resolve_target()?;
        config.validate()
    }
    /// Pure structural validation (no external checker subprocess); safe for `stop`/`bind`.
    pub(crate) fn validate_schema(&self) -> Result<()> {
        crate::config::name(&self.team)?;
        model::identifier(&self.task)?;
        crate::config::absolute(&self.feedback_registry)?;
        self.validate_team_authority()?;
        self.validate_target()?;
        self.validate_role_schemas()?;
        self.validate_tabs()?;
        self.role(&self.dispatcher).map(|_| ())
    }
    fn validate_team_authority(&self) -> Result<()> {
        let reserved = crate::authority::runtime::is_reserved_core_team_name(self.team.as_bytes())?;
        let mut names: Vec<_> = self.roles.iter().map(|r| r.role.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        let facts = crate::decisions::lifecycle::TeamFacts {
            runtime: self.runtime.as_decision(),
            has_host: self.host.is_some(),
            has_app_target: self.app_target.is_some(),
            total_role_count: self.roles.len() as u64,
            distinct_role_count: names.len() as u64,
            dispatcher_in_roles: self.roles.iter().any(|r| r.role == self.dispatcher),
            any_role_has_tab_id: self.roles.iter().any(|r| r.tab_id.is_some()),
            has_workspace_label: self.workspace_label.is_some(),
            team_name_reserved_for_core: reserved,
        };
        let verdict = crate::authority::runtime::validate_team_cross_fields(facts)?;
        self.team_cross_field_result(verdict)
    }
    fn team_cross_field_result(
        &self,
        err: crate::decisions::lifecycle::TeamCrossFieldError,
    ) -> Result<()> {
        use crate::decisions::lifecycle::TeamCrossFieldError;
        if err == TeamCrossFieldError::Ok {
            return Ok(());
        }
        if err == TeamCrossFieldError::RoleTabIdRequiresCore
            && let Some(role) = self.roles.iter().find(|r| r.tab_id.is_some())
        {
            return Err(format!("role {} tab_id needs runtime=core", role.role).into());
        }
        Err(TEAM_CROSS_FIELD_MESSAGES[err as usize].into())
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
            validate_role_schema(role)?;
        }
        crate::config::name(&self.dispatcher)
    }
    /// Per-role tabs place core terminals in the existing App only; workspace_label is TUI-only.
    fn validate_tabs(&self) -> Result<()> {
        if self.runtime != Runtime::Core
            && let Some(role) = self.roles.iter().find(|r| r.tab_id.is_some())
        {
            return Err(format!("role {} tab_id needs runtime=core", role.role).into());
        }
        if self.runtime != Runtime::Tui && self.workspace_label.is_some() {
            return Err("workspace_label needs runtime=tui".into());
        }
        self.validate_labels()
    }
    fn validate_labels(&self) -> Result<()> {
        for role in &self.roles {
            if let Some(label) = &role.label {
                crate::config::label(label)
                    .map_err(|error| format!("role {} label invalid: {error}", role.role))?;
            }
        }
        if let Some(label) = &self.workspace_label {
            crate::config::label(label)
                .map_err(|error| format!("workspace_label invalid: {error}"))?;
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
    pub(super) fn check_placement(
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
    pub(super) fn host(&self) -> Result<&Host> {
        self.host.as_ref().ok_or_else(|| "team host missing".into())
    }
    pub(super) fn app(&self) -> Result<crate::app::Binding> {
        let path = self.app_target.as_ref().ok_or("team app_target missing")?;
        crate::app::Binding::load(path, &self.runtime)
    }
    /// An App record binds `<store>/<team>.json`; each role keeps its own store.
    fn store(&self, role: &Role, dir: &Path) -> PathBuf {
        match self.runtime {
            Runtime::Tui => dir.into(),
            Runtime::Core => role_dir(dir, &role.role),
        }
    }
    pub(super) fn launch_config(
        &self,
        role: &Role,
        dir: &Path,
        instance: Option<&str>,
        shared: &Shared,
    ) -> Result<Config> {
        let app = self.role_app(role)?;
        let app_target = app.is_none().then(|| self.app_target.clone()).flatten();
        let cwd = role.cwd.canonicalize().unwrap_or_else(|_| role.cwd.clone());
        Ok(Config {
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
            auto_compact_override: role.auto_compact_override.clone(),
        })
    }
    /// After the dispatcher starts: its new TUI workspace, or its auto-placed core
    /// project, hosts every later role. External or explicit placement needs nothing.
    pub(super) fn shared(&self, record: &Record) -> Result<Shared> {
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

const TEAM_CROSS_FIELD_MESSAGES: &[&str] = &[
    "",
    "runtime=tui team needs host and no app_target",
    "runtime=core team needs app_target and no host",
    "team needs at least two distinct roles",
    "dispatcher role is not in this team",
    "role tab_id needs runtime=core",
    "workspace_label needs runtime=tui",
    "core team name collides with reserved role artifact filename",
];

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
