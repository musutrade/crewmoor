use crate::{
    Result,
    native::{Runner, pid, strings, text},
    process,
    record::Record,
};
use serde_json::Value;

pub fn create(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let server = runner.call(r, &strings(&["status", "server", "--json"]))?;
    if server["version"].as_str() != Some(expected_version(r)?) {
        return Err("TUI server version mismatch".into());
    }
    r.container_id = Some(container(r, &server)?);
    place(r, runner)?;
    configure_opencode_entry(r, runner)?;
    request_agent(r, runner)
}
fn configure_opencode_entry(r: &mut Record, runner: &impl Runner) -> Result<()> {
    if r.config.agent != crate::config::AgentKind::OpenCode {
        return Ok(());
    }
    let pane = r.handle.as_deref().ok_or("missing returned pane")?;
    let value = runner.call(r, &strings(&["pane", "process-info", "--pane", pane]))?;
    let info = &value["process_info"];
    if info["pane_id"].as_str() != Some(pane) {
        return Err("startup shell pane changed".into());
    }
    let shell = shell_process(info).ok_or("missing owned startup shell")?;
    let command = crate::opencode::prepare::tui_path(r, &shell.executable)?;
    r.terminal_process = Some(shell);
    r.save()?;
    runner.call(r, &strings(&["pane", "run", pane, &command]))?;
    Ok(())
}
fn expected_version(r: &Record) -> Result<&str> {
    if let Some(host) = r.config.tui_host() {
        return Ok(&host.server_version);
    }
    Ok(r.config
        .runtime_version
        .strip_prefix("herdr ")
        .ok_or("TUI runtime version must start with herdr")?)
}
/// Private mode: our own session. Host mode: the existing server's socket, never owned.
fn container(r: &Record, server: &Value) -> Result<String> {
    let Some(host) = r.config.tui_host() else {
        return Ok(r.session.clone());
    };
    if server["socket"].as_str() != host.socket.to_str() {
        return Err("TUI host socket differs from configured host".into());
    }
    Ok(host.socket.display().to_string())
}
/// One team workspace: the first role creates it, later roles open labeled tabs in it.
/// A configured external workspace only receives tabs and is never owned.
fn place(r: &mut Record, runner: &impl Runner) -> Result<()> {
    open_target(r, runner)?;
    let pane = r.handle.clone().ok_or("missing returned pane")?;
    runner.call(
        r,
        &strings(&["pane", "rename", &pane, &r.config.role_label()]),
    )?;
    Ok(())
}
fn open_target(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let external = r.config.tui_host().and_then(|h| h.workspace_id.clone());
    if let Some(id) = external {
        existing_workspace(r, runner, &id)?;
        return create_tab(r, runner, &id, true);
    }
    match r.config.tui_team_workspace().map(str::to_owned) {
        Some(id) => create_tab(r, runner, &id, false),
        None => create_labeled_workspace(r, runner),
    }
}
/// A new workspace's first tab has a default label; rename it to the role.
fn create_labeled_workspace(r: &mut Record, runner: &impl Runner) -> Result<()> {
    create_workspace(r, runner)?;
    let tab = r
        .tui_tab_id()
        .map(str::to_owned)
        .ok_or("missing returned tab")?;
    runner.call(
        r,
        &strings(&["tab", "rename", &tab, &r.config.role_label()]),
    )?;
    Ok(())
}
/// Read-only check that the configured user workspace exists before adding a tab.
fn existing_workspace(r: &Record, runner: &impl Runner, id: &str) -> Result<()> {
    let value = runner.call(r, &strings(&["workspace", "get", id]))?;
    if value["workspace"]["workspace_id"].as_str() != Some(id) {
        return Err("configured workspace does not exist".into());
    }
    Ok(())
}
const HOST_SKIPPED_EMPTY_VARS: &[&str] = &[
    "HERDR_SOCKET_PATH",
    "HERDR_SESSION",
    "HERDR_PANE_ID",
    "HERDR_TAB_ID",
    "HERDR_WORKSPACE_ID",
    "HERDR_ENV",
    "OSC7577_TOKEN",
    // Empty TOOL_RULE_HOOK_* values trigger strict selection in `optional-hook`.
    "TOOL_RULE_HOOK_RULES",
    "TOOL_RULE_HOOK_CONTEXT",
    "TOOL_RULE_HOOK_VERIFY",
];
/// Role environment shared by workspace and tab creation.
fn env_args(r: &Record) -> Vec<String> {
    let mut args = Vec::new();
    let guard_env = role_guard_env(r);
    if r.config.tui_host().is_some() {
        append_host_marker_clears(r, &guard_env, &mut args);
    }
    if let Some(instance) = &r.config.feedback_instance {
        args.extend([
            "--env".into(),
            format!("{}={instance}", crate::feedback::INSTANCE_ENV),
        ]);
    }
    for (key, value) in guard_env {
        args.extend(["--env".into(), format!("{key}={value}")]);
    }
    if let Some(value) = &r.config.auto_compact_override {
        args.extend([
            "--env".into(),
            format!(
                "{}={value}",
                crate::config::ANTIGRAVITY_AUTO_COMPACT_OVERRIDE_ENV
            ),
        ]);
    }
    if r.config.agent == crate::config::AgentKind::OpenCode {
        crate::opencode::prepare::workspace_env(r, &mut args);
    }
    args
}
fn role_guard_env(r: &Record) -> Vec<(String, String)> {
    let Some(guard) = &r.config.tool_guard else {
        return Vec::new();
    };
    if r.config.agent == crate::config::AgentKind::OpenCode {
        return Vec::new();
    }
    guard.environment()
}
fn append_host_marker_clears(r: &Record, guard_env: &[(String, String)], args: &mut Vec<String>) {
    for &key in crate::app::CHILD_MARKERS {
        if keep_host_marker(r, guard_env, key) {
            continue;
        }
        args.extend(["--env".into(), format!("{key}=")]);
    }
}
fn keep_host_marker(r: &Record, guard_env: &[(String, String)], key: &str) -> bool {
    HOST_SKIPPED_EMPTY_VARS.contains(&key)
        || (key == crate::feedback::INSTANCE_ENV && r.config.feedback_instance.is_some())
        || (key == crate::config::ANTIGRAVITY_AUTO_COMPACT_OVERRIDE_ENV
            && r.config.auto_compact_override.is_some())
        || (key == crate::opencode::prepare::LAUNCH_ENV
            && r.config.agent == crate::config::AgentKind::OpenCode)
        || guard_env.iter().any(|(name, _)| name == key)
}
pub fn workspace_args(r: &Record) -> Vec<String> {
    let mut args = strings(&["workspace", "create", "--cwd"]);
    args.push(r.config.cwd.display().to_string());
    args.extend(strings(&[
        "--label",
        &r.config.workspace_title(),
        "--no-focus",
    ]));
    args.extend(env_args(r));
    args
}
pub fn tab_args(r: &Record, workspace: &str) -> Vec<String> {
    let mut args = strings(&["tab", "create", "--workspace", workspace, "--cwd"]);
    args.push(r.config.cwd.display().to_string());
    args.extend(strings(&["--label", &r.config.role_label(), "--no-focus"]));
    args.extend(env_args(r));
    args
}
fn set_tui_placement(
    r: &mut Record,
    terminal: String,
    workspace: String,
    tab: String,
    owned: bool,
) {
    let socket_inode = r.socket_inode();
    r.host_state = crate::host::spec::HostRecordState::HerdrTui {
        socket_inode,
        terminal_id: Some(terminal),
        workspace_id: Some(workspace),
        tab_id: Some(tab),
        workspace_owned: Some(owned),
    };
}
fn create_workspace(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let value = runner.call(r, &workspace_args(r))?;
    r.handle = Some(text(&value, "/root_pane/pane_id")?);
    let owned = crate::authority::runtime::decide_tui_workspace_owned(false, false, true)?;
    set_tui_placement(
        r,
        text(&value, "/root_pane/terminal_id")?,
        text(&value, "/workspace/workspace_id")?,
        text(&value, "/tab/tab_id")?,
        owned,
    );
    r.phase = crate::record::Phase::WorkspaceCreated;
    r.save()
}
fn create_tab(
    r: &mut Record,
    runner: &impl Runner,
    workspace: &str,
    external_host_workspace: bool,
) -> Result<()> {
    let value = runner.call(r, &tab_args(r, workspace))?;
    let actual_workspace = text(&value, "/root_pane/workspace_id")?;
    let owned = crate::authority::runtime::decide_tui_workspace_owned(
        external_host_workspace,
        !external_host_workspace,
        actual_workspace == workspace,
    )?;
    r.handle = Some(text(&value, "/root_pane/pane_id")?);
    set_tui_placement(
        r,
        text(&value, "/root_pane/terminal_id")?,
        actual_workspace.clone(),
        text(&value, "/tab/tab_id")?,
        owned,
    );
    r.phase = crate::record::Phase::TabCreated;
    r.save()?;
    if actual_workspace != workspace {
        return Err("tab created outside the team workspace".into());
    }
    Ok(())
}
pub fn launch_args(r: &Record) -> Result<Vec<String>> {
    let pane = r.handle.as_deref().ok_or("missing returned pane")?;
    let mut args = strings(&[
        "agent",
        "start",
        &r.config.scoped_name(),
        "--kind",
        r.config.agent.executable_name(),
        "--pane",
        pane,
        "--timeout",
        "5000",
        "--",
    ]);
    if r.config.agent == crate::config::AgentKind::OpenCode {
        args.extend(crate::opencode::prepare::tui_arguments(&r.config));
    } else {
        args.extend(r.config.interactive_args());
    }
    Ok(args)
}
fn request_agent(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let args = launch_args(r)?;
    r.guard()?;
    r.request_issued = true;
    r.phase = crate::record::Phase::AgentRequestIntent;
    r.save()?;
    match runner.call(r, &args) {
        Ok(value) => {
            verify_target(r, &value["agent"])?;
            if r.config.agent == crate::config::AgentKind::OpenCode {
                r.opencode_native = Some(
                    serde_json::json!({"source":"herdr/agent.start","scope":"reported root/subtree; may persist on home; not current-page proof","reported_session":value["agent"]["agent_session"],"bound_session_state":"unknown"}),
                );
            }
            r.accepted = Some(true);
            r.native_name = crate::native::optional_text(&value["agent"], "name")?.map(Into::into);
        }
        Err(error) => r.request_error = Some(crate::failure::code(error.as_ref()).into()),
    }
    r.save()
}
pub fn target(r: &Record, runner: &impl Runner) -> Result<Value> {
    let pane = r.handle.as_deref().ok_or("missing returned pane")?;
    let value = runner.call(r, &strings(&["pane", "get", pane]))?;
    verify_target(r, &value["pane"])?;
    Ok(value)
}
pub fn verify_target(r: &Record, value: &Value) -> Result<()> {
    if value["pane_id"].as_str() != r.handle.as_deref() {
        return Err("pane changed".into());
    }
    if value["terminal_id"].as_str() != r.tui_terminal_id() {
        return Err("terminal changed".into());
    }
    if value["workspace_id"].as_str() != r.tui_workspace_id() {
        return Err("workspace changed".into());
    }
    Ok(())
}
pub fn observe(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let pane = r.handle.as_deref().ok_or("missing returned pane")?;
    let value = runner.call(r, &strings(&["pane", "process-info", "--pane", pane]))?;
    let info = &value["process_info"];
    if info["pane_id"].as_str() != Some(pane) {
        return Err("process-info pane changed".into());
    }
    if let Some(shell) = shell_process(info) {
        r.terminal_process = Some(shell);
    }
    let current = observed_agent(r, info)?;
    r.process_verified = process::remember(&mut r.agent_process, current)?;
    // Do not persist unrelated foreground argv or container semantic status.
    Ok(())
}
fn shell_process(info: &Value) -> Option<process::Identity> {
    process::identity(pid(info, "/shell_pid").ok()?).ok()
}
fn observed_agent(r: &Record, info: &Value) -> Result<Option<process::Identity>> {
    let Some(list) = info["foreground_processes"].as_array() else {
        return Ok(None);
    };
    let mut matches = list
        .iter()
        .filter(|value| value["name"] == r.config.agent.executable_name());
    let Some(value) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err("multiple matching Agent processes; location unknown".into());
    }
    let executable = crate::engine::launched_executable(r);
    Ok(Some(process::agent_identity(
        pid(value, "/pid")?,
        process::Expected::pick(r.agent_image.as_ref(), &executable),
        &r.config.cwd,
    )?))
}
pub fn stop(r: &mut Record, runner: &impl Runner) -> Result<bool> {
    if let Some(pane) = r.handle.clone() {
        // Only CrewMoor-created workspaces may close; older records always created theirs.
        let may_close = r.tui_workspace_owned() != Some(false) && workspace_may_close(r, runner)?;
        close_target(r, &pane, runner)?;
        close_empty_workspace(r, runner, may_close)?;
    }
    if !r.server_owned {
        return Ok(false);
    }
    stop_empty(r, runner)
}
fn stop_empty(r: &Record, runner: &impl Runner) -> Result<bool> {
    let value = runner.call(r, &strings(&["workspace", "list"]))?;
    let list = value["workspaces"]
        .as_array()
        .ok_or("missing workspace inventory")?;
    if !list.is_empty() {
        return Ok(false);
    }
    r.guard()?;
    runner.call(r, &strings(&["session", "stop", &r.session, "--json"]))?;
    Ok(true)
}
fn workspace_may_close(r: &Record, runner: &impl Runner) -> Result<bool> {
    let id = r.tui_workspace_id().ok_or("missing returned workspace")?;
    let value = runner.call(r, &strings(&["workspace", "get", id]))?;
    if value["workspace"]["workspace_id"].as_str() != Some(id) {
        return Err("workspace changed".into());
    }
    Ok(value["workspace"]["pane_count"].as_u64() == Some(1)
        && value["workspace"]["tab_count"].as_u64() == Some(1))
}
fn close_empty_workspace(r: &Record, runner: &impl Runner, eligible: bool) -> Result<()> {
    if !eligible {
        return Ok(());
    }
    let value = runner.call(r, &strings(&["workspace", "list"]))?;
    let list = value["workspaces"]
        .as_array()
        .ok_or("missing workspace inventory")?;
    let Some(own) = list
        .iter()
        .find(|w| w["workspace_id"].as_str() == r.tui_workspace_id())
    else {
        return Ok(());
    };
    if !empty_workspace(own) {
        return Ok(());
    }
    let id = r.tui_workspace_id().ok_or("missing returned workspace")?;
    runner.call(r, &strings(&["workspace", "close", id]))?;
    Ok(())
}
fn empty_workspace(value: &Value) -> bool {
    value["pane_count"].as_u64() == Some(0)
        && value["tab_count"].as_u64().is_some_and(|count| count <= 1)
}
fn close_target(r: &mut Record, pane: &str, runner: &impl Runner) -> Result<()> {
    target(r, runner)?;
    r.ending_process = r.agent_process.clone();
    r.save()?;
    runner.call(r, &strings(&["pane", "close", pane]))?;
    runner.absent(r, &strings(&["pane", "get", pane]))?;
    crate::engine::confirm_target_exit(r)?;
    r.phase = crate::record::Phase::TargetRemoved;
    r.save()
}
