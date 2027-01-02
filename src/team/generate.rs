//! Read-only discovery fills factual fields; task choices come only from the template.
use super::{Role, Team};
use crate::{
    Result, app_target,
    config::{self, AgentKind, Runtime},
    feedback::{Evidence, model},
    host::{HostAdapter, spec::RoleHostPlacement},
    native,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: crewmoor team generate TEMPLATE [--output NEW_TEAM.toml] [--runtime tui|core|orca] [--orca-worktree SELECTOR] [--orca-environment SELECTOR]";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Template {
    team: String,
    task: String,
    runtime: Runtime,
    runtime_binary: Option<PathBuf>,
    #[serde(rename = "runtime_version")]
    _runtime_version: Option<String>,
    host: Option<HostInput>,
    app_target: Option<PathBuf>,
    orca: Option<OrcaInput>,
    feedback_registry: PathBuf,
    evidence: Evidence,
    dispatcher: String,
    #[serde(default)]
    workspace_label: Option<String>,
    roles: Vec<RoleInput>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostInput {
    socket: PathBuf,
    #[serde(rename = "server_version")]
    _server_version: Option<String>,
    #[serde(default)]
    workspace_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrcaInput {
    worktree: String,
    #[serde(default)]
    environment: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleInput {
    role: String,
    cwd: PathBuf,
    agent: AgentKind,
    agent_executable: Option<PathBuf>,
    #[serde(rename = "agent_version")]
    _agent_version: Option<String>,
    #[serde(default)]
    agent_args: Vec<String>,
    initial_prompt: Option<String>,
    message_constraint: Option<String>,
    tool_policy: Option<crate::tool_policy::Policy>,
    tab_id: Option<String>,
    #[serde(default)]
    worktree: Option<String>,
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

#[derive(Default)]
struct CliOverrides {
    template: Option<PathBuf>,
    output: Option<PathBuf>,
    runtime: Option<Runtime>,
    orca_worktree: Option<String>,
    orca_environment: Option<String>,
}

pub fn validate_template(path: &Path) -> Result<()> {
    let _: Template = toml::from_str(&fs::read_to_string(path)?)?;
    Ok(())
}
pub(super) fn cli(args: &[String]) -> Result<()> {
    let opts = parse_cli(args)?;
    let template_path = opts.template.ok_or(USAGE)?;
    let mut template: Template = toml::from_str(&fs::read_to_string(template_path)?)?;
    apply_overrides(
        &mut template,
        opts.runtime,
        opts.orca_worktree,
        opts.orca_environment,
    )?;
    let content = generate(template)?;
    app_target::write_output(&opts.output, &content)
}

fn parse_cli(args: &[String]) -> Result<CliOverrides> {
    let mut opts = CliOverrides::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        feed_cli_arg(arg, &mut iter, &mut opts)?;
    }
    Ok(opts)
}

fn feed_cli_arg<'a>(
    arg: &str,
    iter: &mut impl Iterator<Item = &'a String>,
    opts: &mut CliOverrides,
) -> Result<()> {
    match arg {
        "--output" => set_once(
            &mut opts.output,
            PathBuf::from(next_value(iter)?),
            "--output",
        ),
        "--runtime" => set_once(
            &mut opts.runtime,
            parse_runtime(next_value(iter)?)?,
            "--runtime",
        ),
        "--orca-worktree" | "--orca-environment" => feed_orca_cli_arg(arg, iter, opts),
        flag if flag.starts_with('-') => Err(USAGE.into()),
        path => set_once(&mut opts.template, PathBuf::from(path), "template"),
    }
}

fn feed_orca_cli_arg<'a>(
    arg: &str,
    iter: &mut impl Iterator<Item = &'a String>,
    opts: &mut CliOverrides,
) -> Result<()> {
    let value = next_value(iter)?.to_owned();
    if arg == "--orca-worktree" {
        return set_once(&mut opts.orca_worktree, value, "--orca-worktree");
    }
    set_once(&mut opts.orca_environment, value, "--orca-environment")
}

fn next_value<'a>(iter: &mut impl Iterator<Item = &'a String>) -> Result<&'a str> {
    iter.next().map(String::as_str).ok_or_else(|| USAGE.into())
}

fn set_once<T>(slot: &mut Option<T>, value: T, label: &str) -> Result<()> {
    if slot.is_some() {
        return Err(format!("duplicate {label} argument").into());
    }
    *slot = Some(value);
    Ok(())
}

fn parse_runtime(raw: &str) -> Result<Runtime> {
    match raw {
        "tui" => Ok(Runtime::Tui),
        "core" => Ok(Runtime::Core),
        "orca" => Ok(Runtime::Orca),
        _ => Err(format!("unsupported --runtime {raw}; expected tui, core, or orca").into()),
    }
}

fn apply_overrides(
    template: &mut Template,
    runtime: Option<Runtime>,
    orca_worktree: Option<String>,
    orca_environment: Option<String>,
) -> Result<()> {
    if let Some(rt) = runtime {
        template.runtime = rt;
    }
    let has_orca_override = orca_worktree.is_some() || orca_environment.is_some();
    if !has_orca_override {
        return Ok(());
    }
    if template.runtime != Runtime::Orca {
        return Err("--orca-worktree and --orca-environment require runtime=orca".into());
    }
    merge_orca_overrides(template, orca_worktree, orca_environment)
}

fn merge_orca_overrides(
    template: &mut Template,
    worktree: Option<String>,
    environment: Option<String>,
) -> Result<()> {
    let existing = template.orca.take();
    let final_worktree = worktree
        .or_else(|| existing.as_ref().map(|o| o.worktree.clone()))
        .ok_or("--orca-worktree or [orca].worktree is required for runtime=orca")?;
    let final_env = environment.or_else(|| existing.and_then(|o| o.environment));
    template.orca = Some(OrcaInput {
        worktree: final_worktree,
        environment: final_env,
    });
    Ok(())
}

fn generate(input: Template) -> Result<String> {
    let adapter = HostAdapter::for_runtime(&input.runtime);
    let runtime_binary = executable(input.runtime_binary.as_deref(), adapter.cli_name())?;
    let runtime_version = version(&runtime_binary)?;
    let (host_spec, server_version, layout) =
        adapter.discover_team(crate::host::DiscoverInput {
            binary: &runtime_binary,
            client_version: &runtime_version,
            tui_socket: input.host.as_ref().map(|h| h.socket.as_path()),
            tui_workspace_id: input.host.as_ref().and_then(|h| h.workspace_id.clone()),
            tui_workspace_label: input.workspace_label,
            core_app_target: input.app_target.as_deref(),
            orca_worktree: input.orca.as_ref().map(|o| o.worktree.clone()),
            orca_environment: input.orca.as_ref().and_then(|o| o.environment.clone()),
        })?;
    let roles = input
        .roles
        .into_iter()
        .map(role)
        .collect::<Result<Vec<_>>>()?;
    let team = Team {
        schema_version: Some(crate::config::CURRENT_SCHEMA_VERSION),
        team: input.team,
        task: input.task,
        runtime: input.runtime,
        runtime_binary,
        runtime_version,
        feedback_registry: input.feedback_registry,
        evidence: input.evidence,
        dispatcher: input.dispatcher,
        host_spec: Some(host_spec),
        escalation_sink: None,
        roles,
    };
    render(team, server_version, layout)
}
fn render(team: Team, server_version: String, layout: Option<Value>) -> Result<String> {
    team.validate_for_launch()?;
    if let Some(layout) = layout {
        team.check_placement(&mut |_| Ok(layout.clone()))?;
    }
    let serialized = toml::to_string(&team)?;
    Ok(format!(
        "# Generated by crewmoor team generate; review task and placement choices.\n# Runtime server version: {} (client runtime_version is separate).\n{}",
        server_version, serialized
    ))
}
fn role(input: RoleInput) -> Result<Role> {
    validate_role_input(&input)?;
    let agent_executable = agent_executable(
        input.agent_executable.as_deref(),
        input.agent.executable_name(),
    )?;
    let host_placement = role_host_placement(input.tab_id, input.worktree)?;
    Ok(Role {
        role: input.role,
        cwd: input.cwd,
        agent: input.agent,
        agent_executable,
        agent_version: None,
        agent_args: input.agent_args,
        initial_prompt: input.initial_prompt,
        message_constraint: input.message_constraint,
        label: input.label,
        trust_cwd: input.trust_cwd,
        auto_compact_override: input.auto_compact_override,
        workspace_mode: input.workspace_mode,
        tool_policy: input.tool_policy,
        opencode: input.opencode,
        host_placement,
    })
}
fn role_host_placement(
    tab_id: Option<String>,
    worktree: Option<String>,
) -> Result<Option<RoleHostPlacement>> {
    match (tab_id, worktree) {
        (Some(_), Some(_)) => {
            Err("role cannot specify both Herdr Core tab_id and Orca worktree".into())
        }
        (Some(tab_id), None) => Ok(Some(RoleHostPlacement::HerdrCore {
            tab_id: Some(tab_id),
        })),
        (None, Some(worktree)) => Ok(Some(RoleHostPlacement::Orca {
            worktree: Some(worktree),
        })),
        (None, None) => Ok(None),
    }
}

fn validate_role_input(input: &RoleInput) -> Result<()> {
    validate_role_cwd(&input.cwd)?;
    config::validate_args(&input.agent, &input.agent_args)?;
    if input.trust_cwd {
        config::validate_trust_cwd(&input.agent, &input.agent_args, &input.cwd)?;
    }
    if let Some(value) = &input.auto_compact_override {
        config::validate_auto_compact_override(&input.agent, value)?;
    }
    config::initial_prompt(&input.agent, input.initial_prompt.as_deref())
}
fn validate_role_cwd(cwd: &Path) -> Result<()> {
    config::absolute(cwd)?;
    if !cwd.is_dir() {
        return Err("role cwd is not an existing directory".into());
    }
    Ok(())
}
fn version(binary: &Path) -> Result<String> {
    let version = native::version(binary)?;
    model::identifier(&version)?;
    Ok(version)
}
fn agent_executable(hint: Option<&Path>, default: &str) -> Result<PathBuf> {
    if let Some(path) = hint {
        return require_agent_executable(path);
    }
    let path = env::var_os("PATH").ok_or("PATH is unset; provide an explicit executable")?;
    let found = env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(default))
        .find(|path| crate::fs_util::is_executable(path))
        .ok_or_else(|| format!("executable {default} not found on PATH"))?;
    require_agent_executable(&found)
}
fn require_agent_executable(path: &Path) -> Result<PathBuf> {
    config::absolute(path)?;
    if !crate::fs_util::is_executable(path) {
        return Err(format!("not an executable file: {}", path.display()).into());
    }
    Ok(path.to_path_buf())
}
fn executable(hint: Option<&Path>, default: &str) -> Result<PathBuf> {
    if let Some(path) = hint {
        return require_executable(path);
    }
    let path = env::var_os("PATH").ok_or("PATH is unset; provide an explicit executable")?;
    let found = env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(default))
        .find(|path| crate::fs_util::is_executable(path))
        .ok_or_else(|| format!("executable {default} not found on PATH"))?;
    require_executable(&found)
}
fn require_executable(path: &Path) -> Result<PathBuf> {
    if !crate::fs_util::is_executable(path) {
        return Err(format!("not an executable file: {}", path.display()).into());
    }
    Ok(path.canonicalize()?)
}
