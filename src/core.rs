use crate::{
    Result, holders,
    native::{Runner, pid, strings, text},
    process,
    record::Record,
};
use serde_json::Value;

pub fn status(r: &Record, runner: &impl Runner) -> Result<Value> {
    let value = runner.call(r, &strings(&["server", "status"]))?;
    if value["version"].as_str() != r.config.runtime_version.strip_prefix("hc ") {
        return Err("core server version mismatch".into());
    }
    let server = r.server.as_ref().ok_or("missing core server identity")?;
    let actual = process::identity(pid(&value, "/pid")?)?;
    if !server.same_process(&actual) {
        return Err(format!(
            "native core server changed: {}",
            process::mismatch("core-server", server, &actual)
        )
        .into());
    }
    Ok(value)
}
pub fn create(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let value = status(r, runner)?;
    crate::app::check_host(r, &value)?;
    crate::app::check_layout(r, runner)?;
    r.container_id = Some(text(&value, "/core/id")?);
    request_agent(r, runner)?;
    if r.server_owned {
        capture_holders(r, runner)?;
    }
    Ok(())
}
fn request_agent(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let args = launch_args(r)?;
    r.request_issued = true;
    r.phase = crate::record::Phase::AgentRequestIntent;
    r.save()?;
    let value = runner.call(r, &args)?;
    r.accepted = Some(true);
    let handle = text(&value, "/address")?;
    if let Some(app) = r.config.core_app()
        && let crate::host::spec::HostRecordState::HerdrCore { app_terminal, .. } =
            &mut r.host_state
    {
        *app_terminal = Some(format!("{}/{handle}", app.machine));
    }
    r.handle = Some(handle);
    r.save()
}
fn capture_holders(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let value = instance_status(r, runner)?;
    let parsed = holders::read(&value)?;
    if let crate::host::spec::HostRecordState::HerdrCore { core_holders, .. } = &mut r.host_state {
        *core_holders = Some(parsed);
    }
    r.save()
}
fn instance_status(r: &Record, runner: &impl Runner) -> Result<Value> {
    let value = status(r, runner)?;
    if r.container_id.as_deref() != Some(text(&value, "/core/id")?.as_str()) {
        return Err("core instance changed".into());
    }
    Ok(value)
}
pub fn launch_args(r: &Record) -> Result<Vec<String>> {
    let mut args = strings(&[
        "run",
        "--bg",
        "--no-parent",
        "--no-notify",
        "--name",
        &r.config.scoped_name(),
        "--cwd",
    ]);
    args.push(r.config.cwd.display().to_string());
    args.extend(strings(&[
        "--label",
        &format!("crewmoor-owner={}", r.owner),
        "--label",
        &format!("crewmoor-team={}", r.config.team),
        "--label",
        &format!("crewmoor-role={}", r.config.role),
    ]));
    if let Some(app) = r.config.core_app() {
        let (space, tab) = app.local_ids()?;
        args.extend(strings(&[
            "--keep",
            "--label",
            &format!("herdr.space={space}"),
            "--label",
            &format!("herdr.tab={tab}"),
        ]));
    }
    if let Some(project) = r.core_project() {
        args.extend(strings(&[
            "--label",
            &format!("crewmoor-project={}", project.id),
        ]));
    }
    args.push("--".into());
    args.extend(launch_argv(r));
    Ok(args)
}
pub fn launch_argv(r: &Record) -> Vec<String> {
    if r.config.agent == crate::config::AgentKind::OpenCode {
        return crate::opencode::prepare::core_argv(r);
    }
    if r.config.core_app().is_some() || r.config.auto_compact_override.is_some() {
        return crate::app::child_argv(&r.config);
    }
    r.config.argv()
}
pub fn target(r: &Record, runner: &impl Runner) -> Result<Value> {
    let handle = r.handle.as_deref().ok_or("missing returned terminal")?;
    let value = runner.call(r, &strings(&["get", handle]))?;
    verify_target(r, &value)?;
    Ok(value)
}
pub fn inspect_target(r: &mut Record, runner: &impl Runner) -> Result<Value> {
    let handle = r.handle.as_deref().ok_or("missing returned terminal")?;
    let value = runner.call(r, &strings(&["get", handle]))?;
    verify_identity(r, &value)?;
    let generation = value["created_ms"].as_u64().ok_or("missing generation")?;
    if let Some(expected) = r.created_ms {
        if expected != generation {
            return Err("terminal generation changed".into());
        }
    } else {
        r.created_ms = Some(generation);
        r.save()?;
    }
    Ok(value)
}
pub fn verify_target(r: &Record, value: &Value) -> Result<()> {
    verify_identity(r, value)?;
    let generation = r.created_ms.ok_or("unknown terminal generation")?;
    if value["created_ms"].as_u64() != Some(generation) {
        return Err("terminal generation changed".into());
    }
    Ok(())
}
fn verify_identity(r: &Record, value: &Value) -> Result<()> {
    if Some(text(value, "/address")?) != r.handle {
        return Err("terminal changed".into());
    }
    if value["labels"]["crewmoor-owner"].as_str() != Some(&r.owner) {
        return Err("terminal owner changed".into());
    }
    if value["labels"]["crewmoor-team"].as_str() != Some(&r.config.team) {
        return Err("terminal team changed".into());
    }
    if value["argv"] != serde_json::to_value(launch_argv(r))? {
        return Err("terminal launch argv changed".into());
    }
    if !same_cwd(value["cwd"].as_str(), &r.config.cwd) {
        return Err("terminal cwd changed".into());
    }
    Ok(())
}
pub(crate) fn same_cwd(actual: Option<&str>, expected: &std::path::Path) -> bool {
    let Some(actual) = actual else {
        return false;
    };
    let actual_path = std::path::Path::new(actual);
    if actual_path == expected {
        return true;
    }
    match (
        std::fs::canonicalize(actual_path),
        std::fs::canonicalize(expected),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}
pub fn observe(r: &mut Record, value: Value) -> Result<()> {
    if r.config.agent == crate::config::AgentKind::OpenCode {
        r.opencode_native = Some(
            serde_json::json!({"source":"native-osc7501/core-terminal.get","scope":"terminal aggregate and native records; no selected-session proof","reported":value["reported"],"status":value["status"],"records":value["records"],"bound_session_state":"unknown"}),
        );
    }
    r.native_name = crate::native::optional_text(&value, "name")?.map(Into::into);
    let current = observed_process(r, &value)?;
    r.process_verified = process::remember(&mut r.agent_process, current)?;
    Ok(())
}
fn observed_process(r: &Record, value: &Value) -> Result<Option<process::Identity>> {
    if value["pid"].is_null() || value["state"] != "live" {
        return Ok(None);
    }
    let child_pid = pid(value, "/pid")?;
    let executable = crate::engine::launched_executable(r);
    let expected = process::Expected::pick(r.agent_image.as_ref(), &executable);
    let env_wrapped = launch_argv(r).first().map(String::as_str) == Some(crate::app::ENV_PROGRAM);
    let env_image = env_wrapped
        .then(|| process::Executable::capture(std::path::Path::new(crate::app::ENV_PROGRAM)).ok())
        .flatten();
    observe_pid_with_env_settle(child_pid, expected, &r.config.cwd, env_image.as_ref()).map(Some)
}
fn observe_pid_with_env_settle(
    child_pid: u32,
    expected: process::Expected<'_>,
    cwd: &std::path::Path,
    env_image: Option<&process::Executable>,
) -> Result<process::Identity> {
    settle_env_exec(
        25,
        std::time::Duration::from_millis(20),
        &mut || process::agent_identity(child_pid, expected_ref(&expected), cwd),
        &mut || is_still_env_wrapper(child_pid, env_image),
    )
}
fn expected_ref<'a>(expected: &'a process::Expected<'a>) -> process::Expected<'a> {
    match expected {
        process::Expected::Image(image) => process::Expected::Image(image),
        process::Expected::Path(path) => process::Expected::Path(path),
    }
}
fn is_still_env_wrapper(child_pid: u32, env_image: Option<&process::Executable>) -> bool {
    let Some(env) = env_image else {
        return false;
    };
    process::identity(child_pid)
        .ok()
        .is_some_and(|actual| actual.image() == Some((env.dev, env.ino)))
}
fn settle_env_exec(
    retries: usize,
    pause: std::time::Duration,
    probe: &mut impl FnMut() -> Result<process::Identity>,
    still_env: &mut impl FnMut() -> bool,
) -> Result<process::Identity> {
    for attempt in 0..=retries {
        match probe() {
            Ok(identity) => return Ok(identity),
            Err(_) if attempt < retries && still_env() => std::thread::sleep(pause),
            Err(error) => return Err(error),
        }
    }
    probe()
}
pub fn stop(r: &mut Record, runner: &impl Runner) -> Result<bool> {
    if !r.server_owned && r.handle.is_none() {
        if !r.request_issued {
            return Ok(false);
        }
        return Err("App target unknown; terminal binding retained".into());
    }
    if r.handle.is_some() {
        stop_target(r, runner)?;
    }
    if !r.server_owned {
        return Ok(false);
    }
    stop_empty(r, runner)
}
fn stop_target(r: &mut Record, runner: &impl Runner) -> Result<()> {
    let value = target(r, runner)?;
    let handle = r
        .handle
        .as_deref()
        .ok_or("missing returned terminal")?
        .to_owned();
    r.ending_process = r.agent_process.clone();
    r.save()?;
    if value["state"] == "live" {
        runner.call(r, &strings(&["kill", &handle]))?;
    }
    finish_terminal(r, &handle, runner)
}
fn finish_terminal(r: &mut Record, handle: &str, runner: &impl Runner) -> Result<()> {
    wait_finished(r, runner, 20, std::time::Duration::from_millis(50))?;
    runner.call(r, &strings(&["rm", handle]))?;
    runner.absent(r, &strings(&["get", handle]))?;
    crate::engine::confirm_target_exit(r)?;
    r.phase = crate::record::Phase::TargetRemoved;
    r.save()
}
fn wait_finished(
    r: &Record,
    runner: &impl Runner,
    retries: usize,
    pause: std::time::Duration,
) -> Result<()> {
    for attempt in 0..=retries {
        let state = target(r, runner)?;
        if state["state"] == "finished" {
            return Ok(());
        }
        if state["state"] != "live" || attempt == retries {
            return Err("terminal exit unknown".into());
        }
        std::thread::sleep(pause);
    }
    Err("terminal exit unknown".into())
}
fn stop_empty(r: &mut Record, runner: &impl Runner) -> Result<bool> {
    let value = runner.call(r, &strings(&["ls", "--all"]))?;
    let list = value["terminals"]
        .as_array()
        .ok_or("missing terminal inventory")?;
    if !list.is_empty() {
        return Ok(false);
    }
    capture_holders(r, runner)?;
    r.guard()?;
    runner.call(r, &strings(&["server", "stop"]))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AgentKind, Config, Runtime};
    use serde_json::json;
    use std::{cell::RefCell, os::unix::fs::symlink, time::Duration};

    struct SeqRunner {
        replies: RefCell<Vec<Result<Value>>>,
    }
    impl Runner for SeqRunner {
        fn boot(&self, _: &Record) -> Result<process::Identity> {
            Err("unused".into())
        }
        fn call(&self, _: &Record, _: &[String]) -> Result<Value> {
            self.replies.borrow_mut().remove(0)
        }
    }

    fn test_record(dir: &std::path::Path, cwd: std::path::PathBuf) -> Record {
        let cfg = Config {
            schema_version: None,
            team: "t".into(),
            role: "dev".into(),
            runtime: Runtime::Core,
            cwd,
            store: dir.join("store"),
            endpoint_dir: None,
            runtime_binary: "/bin/true".into(),
            runtime_version: "hc 0.1.23".into(),
            agent: AgentKind::Codex,
            agent_executable: "/bin/true".into(),
            agent_version: None,
            agent_args: Vec::new(),
            feedback_instance: None,
            initial_prompt: None,
            opencode: None,
            feedback_registry: None,
            tool_guard: None,
            label: None,
            trust_cwd: false,
            defer_initial_prompt: false,
            auto_compact_override: None,
            host_spec: None,
        };
        let mut rec = Record::prepare(cfg, &dir.join("launch")).unwrap();
        rec.handle = Some("t1".into());
        rec.created_ms = Some(7);
        rec
    }

    #[test]
    fn same_cwd_and_env_exec_settle_handle_symlinks_and_races() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        symlink(&real, &link).unwrap();
        assert!(same_cwd(link.to_str(), &real));
        assert!(same_cwd(real.to_str(), &link));
        assert!(!same_cwd(None, &real));
        assert!(!same_cwd(Some("/nonexistent-crewmoor-cwd-xyz"), &real));

        let mut attempts = 0usize;
        let expected_id = process::identity(std::process::id()).unwrap();
        let resolved = settle_env_exec(
            3,
            Duration::ZERO,
            &mut || {
                attempts += 1;
                if attempts < 3 {
                    Err("still env".into())
                } else {
                    Ok(expected_id.clone())
                }
            },
            &mut || true,
        )
        .unwrap();
        assert_eq!(attempts, 3);
        assert_eq!(resolved, expected_id);

        let mut fail_attempts = 0usize;
        let failed = settle_env_exec(
            3,
            Duration::ZERO,
            &mut || {
                fail_attempts += 1;
                Err("wrong exe".into())
            },
            &mut || false,
        );
        assert!(failed.is_err());
        assert_eq!(fail_attempts, 1);
    }

    #[test]
    fn wait_finished_polls_live_to_finished_and_rejects_stuck_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        symlink(&real, &link).unwrap();
        let rec = test_record(dir.path(), link.clone());
        assert_eq!(rec.config.cwd, real.canonicalize().unwrap());
        let mk = |state: &str| {
            json!({
                "address": "t1",
                "created_ms": 7,
                "state": state,
                "cwd": link.to_str().unwrap(),
                "argv": launch_argv(&rec),
                "labels": {"crewmoor-owner": rec.owner, "crewmoor-team": rec.config.team}
            })
        };
        let runner = SeqRunner {
            replies: RefCell::new(vec![Ok(mk("live")), Ok(mk("finished"))]),
        };
        wait_finished(&rec, &runner, 2, Duration::ZERO).unwrap();

        let stuck = SeqRunner {
            replies: RefCell::new(vec![Ok(mk("live")), Ok(mk("live"))]),
        };
        assert!(wait_finished(&rec, &stuck, 1, Duration::ZERO).is_err());
    }
}
