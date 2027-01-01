use crate::{
    Result,
    config::{Config, Runtime},
    core,
    native::{Native, Runner},
    process,
    record::{Phase, Record},
    tui,
};
use std::{fs, path::Path};

pub fn launch(config: Config, root: &Path, runner: &impl Runner) -> Result<Record> {
    launch_with_observed(config, root, runner, None)
}
pub fn launch_with_observed(
    config: Config,
    root: &Path,
    runner: &impl Runner,
    observed_agent_cli_version: Option<String>,
) -> Result<Record> {
    let mut record = prepare_record(config, root, observed_agent_cli_version)?;
    crate::opencode::prepare::prepare(&record)?;
    start_prepared(&mut record, runner)?;
    Ok(record)
}
fn prepare_record(mut config: Config, root: &Path, observed: Option<String>) -> Result<Record> {
    config.resolve_target()?;
    let mut record = Record::prepare(config, root)?;
    if observed.is_some() {
        record.observed_agent_cli_version = observed;
        record.save()?;
    }
    Ok(record)
}
/// Finish launching a `Record` whose OpenCode launcher alias is already prepared.
pub fn start_prepared(record: &mut Record, runner: &impl Runner) -> Result<()> {
    let _lock = record.lock()?;
    let result = start(record, runner);
    preserve(record, result)
}
fn start(record: &mut Record, runner: &impl Runner) -> Result<()> {
    capture_image(record)?;
    connect_instance(record, runner)?;
    create(record, runner)?;
    inspect(record, runner)
}
/// Capture the launched file's kernel identity before starting the container, so an
/// upgrade on disk during or after startup never invalidates the running process.
fn capture_image(record: &mut Record) -> Result<()> {
    record.agent_image = Some(process::Executable::capture(&launched_executable(record))?);
    if record.config.agent == crate::config::AgentKind::OpenCode {
        record.native_image = Some(process::Executable::capture(
            &record.config.agent_executable,
        )?);
    }
    record.save()
}
/// OpenCode starts through its private alias to this launcher; others start the Agent itself.
pub fn launched_executable(record: &Record) -> std::path::PathBuf {
    if record.config.agent == crate::config::AgentKind::OpenCode {
        return crate::opencode::prepare::alias(record);
    }
    record.config.agent_executable.clone()
}
fn connect_instance(record: &mut Record, runner: &impl Runner) -> Result<()> {
    record.phase = if record.server_owned {
        Phase::ServerRequestIntent
    } else {
        Phase::HostConnectIntent
    };
    record.save()?;
    // An external TUI host is located by its socket only; CrewMoor never boots or owns it.
    if record.config.host.is_none() {
        record.server = Some(runner.boot(record)?);
        record.save()?;
    }
    capture_endpoint(record)?;
    record.phase = if record.server_owned {
        Phase::ServerStarted
    } else {
        Phase::HostConnected
    };
    record.save()
}
fn capture_endpoint(record: &mut Record) -> Result<()> {
    if record.server_owned {
        crate::native::wait_socket(&record.socket())?;
    }
    record.capture_socket()
}
fn create(r: &mut Record, runner: &impl Runner) -> Result<()> {
    match r.config.runtime {
        Runtime::Core => core::create(r, runner),
        Runtime::Tui => tui::create(r, runner),
    }
}
pub fn inspect(record: &mut Record, runner: &impl Runner) -> Result<()> {
    record.guard()?;
    match record.config.runtime {
        Runtime::Core => {
            let value = core::inspect_target(record, runner)?;
            core::observe(record, value)?;
        }
        Runtime::Tui => {
            tui::target(record, runner)?;
            tui::observe(record, runner)?;
        }
    }
    record.phase = Phase::Observed;
    record.agent_status = "unknown".into();
    record.save()
}
pub fn stop(record: &mut Record, runner: &impl Runner) -> Result<()> {
    use crate::decisions::lifecycle::StopPath;
    let path = crate::authority::runtime::decide_stop_path(
        record.phase.as_decision(),
        record.request_issued,
        record.server.is_some(),
        record.handle.is_some(),
    )?;
    match path {
        StopPath::AlreadyStopped => Ok(()),
        StopPath::StopUnstarted => stop_unstarted(record),
        StopPath::GuardAndStop => stop_started(record, runner),
    }
}
fn stop_started(record: &mut Record, runner: &impl Runner) -> Result<()> {
    record.guard()?;
    record.phase = Phase::StopIntent;
    record.save()?;
    let empty = match record.config.runtime {
        Runtime::Core => core::stop(record, runner)?,
        Runtime::Tui => tui::stop(record, runner)?,
    };
    finish_stop(record, empty)
}
fn stop_unstarted(record: &mut Record) -> Result<()> {
    record.process_verified = false;
    record.phase = if record.server_owned {
        Phase::Stopped
    } else {
        Phase::TargetStoppedHostRetained
    };
    record.save()?;
    record.release()
}
fn finish_stop(record: &mut Record, empty: bool) -> Result<()> {
    use crate::decisions::lifecycle::StopFinishAction;
    match crate::authority::runtime::finish_stop_action(record.server_owned, empty)? {
        StopFinishAction::TargetStoppedAndRelease => {
            record.process_verified = false;
            record.phase = Phase::TargetStoppedHostRetained;
            record.save()?;
            record.release()
        }
        StopFinishAction::PartialStopRetainBinding => {
            record.phase = Phase::PartialStop;
            record.process_verified = false;
            record.save()
        }
        StopFinishAction::ConfirmExitAndStop => {
            confirm_exit(record)?;
            record.process_verified = false;
            record.phase = Phase::Stopped;
            record.save()?;
            record.release()
        }
    }
}
fn confirm_exit(record: &Record) -> Result<()> {
    let expected = record.server.as_ref().ok_or("missing server identity")?;
    for identity in [
        Some(expected),
        record.ending_process.as_ref(),
        record.agent_process.as_ref(),
        record.terminal_process.as_ref(),
    ]
    .into_iter()
    .flatten()
    .chain(
        record
            .core_holders
            .iter()
            .flatten()
            .map(|holder| &holder.process),
    ) {
        process::wait_exited(identity)?;
    }
    socket_absent(record)
}
pub fn confirm_target_exit(record: &Record) -> Result<()> {
    for identity in [
        record.agent_process.as_ref(),
        record.terminal_process.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        process::wait_exited(identity)?;
    }
    crate::opencode::confirm_exit(record)?;
    Ok(())
}
fn socket_absent(record: &Record) -> Result<()> {
    match fs::symlink_metadata(record.socket()) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => Err("native socket remains; binding retained".into()),
    }
}
pub fn preserve(record: &mut Record, result: Result<()>) -> Result<()> {
    if let Err(error) = result {
        record.phase = Phase::UnknownOutcome;
        record.process_verified = false;
        if let Err(save_error) = record.save() {
            return Err(
                format!("{error} (additionally failed to save record: {save_error})").into(),
            );
        }
        return Err(error);
    }
    Ok(())
}
pub fn read_config(path: &Path) -> Result<Config> {
    Ok(toml::from_str(&fs::read_to_string(path)?)?)
}
pub fn launch_native(mut config: Config, root: &Path) -> Result<Record> {
    prepare_native_config(&mut config)?;
    let observed = crate::native::observe_agent_version(&config.agent_executable);
    launch_with_observed(config, root, &Native, observed)
}
pub(crate) fn launch_native_observed(
    mut config: Config,
    root: &Path,
    observed_agent_cli_version: Option<String>,
) -> Result<Record> {
    prepare_native_config(&mut config)?;
    launch_with_observed(config, root, &Native, observed_agent_cli_version)
}
fn prepare_native_config(config: &mut Config) -> Result<()> {
    config.resolve_target()?;
    config.validate()?;
    config.agent_executable = config.agent_executable.canonicalize()?;
    crate::native::versions_config(config)
}
pub fn operate(command: &str, root: &Path) -> Result<Record> {
    use crate::decisions::lifecycle::OperateAction;
    if !root.join("record.json").is_file() {
        return Err("launch record missing".into());
    }
    let _lock = crate::record::Lock::take(root)?;
    let mut record = Record::load(root)?;
    let cmd = parse_operate_command(command);
    let phase_before = record.phase.as_decision();
    match crate::authority::runtime::decide_operate_action(cmd, phase_before)? {
        OperateAction::RejectWithoutMutation => Err(reject_operate_error(cmd)),
        OperateAction::NoopAlreadyStopped => Ok(record),
        OperateAction::ExecuteInspect => run_operate(cmd, phase_before, &mut record, inspect),
        OperateAction::ExecuteStop => run_operate(cmd, phase_before, &mut record, stop),
    }
}
fn parse_operate_command(command: &str) -> crate::decisions::lifecycle::OperateCommand {
    use crate::decisions::lifecycle::OperateCommand;
    match command {
        "inspect" => OperateCommand::Inspect,
        "stop" => OperateCommand::Stop,
        _ => OperateCommand::Invalid,
    }
}
fn reject_operate_error(
    cmd: crate::decisions::lifecycle::OperateCommand,
) -> Box<dyn std::error::Error> {
    if cmd == crate::decisions::lifecycle::OperateCommand::Invalid {
        "unknown command".into()
    } else {
        "cannot inspect a stopped launch record".into()
    }
}
fn run_operate(
    cmd: crate::decisions::lifecycle::OperateCommand,
    phase_before: crate::decisions::lifecycle::Phase,
    record: &mut Record,
    op: fn(&mut Record, &Native) -> Result<()>,
) -> Result<Record> {
    let result = op(record, &Native);
    if result.is_err()
        && crate::authority::runtime::should_preserve_unknown_outcome(cmd, phase_before, true)?
    {
        preserve(record, result)?;
    } else {
        result?;
    }
    Record::load(&record.root)
}
const TOP_USAGE: &str = "usage: crewmoor <command> [args]\n\ncommands:\n  launch CONFIG STATE    launch one Agent container\n  inspect STATE          observe a recorded launch\n  stop STATE             stop a recorded launch\n  team ...               generate/start/status/bind/rotate/stop/compact/constraint/allow-rule/rename-tabs\n  message ...            bind/send/query/reconcile/verify-handoff/source team messages\n  trace TEAM_DIR         zero-write read-only causal timeline across roles and rotations\n  project ...            validate .crewmoor/project.json repository workflow contracts\n  batch ...              atomic prepare/check/disband for isolated role worktrees\n  trust-check ...        cross-component SHA-256 and protocol trust handshake\n  feedback ...           register/hook/show/repair/report/hooks\n  issue ...              assign/next/current/done GitHub issues\n  app-target ...         generate an App/core target file\n  tool-policy ...        verify role tool-rule-hook context\n  --version              print version\n  --help, -h             print this help";

pub(crate) fn print_help(args: &[String], usage: &str) -> bool {
    if let [flag] = args
        && matches!(flag.as_str(), "--help" | "-h")
    {
        println!("{usage}");
        return true;
    }
    false
}
pub fn cli(args: &[String]) -> Result<()> {
    let Some((cmd, rest)) = args.split_first() else {
        return lifecycle_cli(args);
    };
    if let Some(res) = dispatch_core_cli(cmd, rest) {
        return res;
    }
    dispatch_ops_cli(cmd, rest, args)
}
fn dispatch_core_cli(cmd: &str, rest: &[String]) -> Option<Result<()>> {
    match cmd {
        "app-target" => Some(crate::app_target::cli(rest)),
        "feedback" => Some(crate::feedback::cli(rest)),
        "issue" => Some(crate::issue::cli(rest)),
        "message" => Some(crate::message::cli(rest)),
        "team" => Some(crate::team::cli(rest)),
        _ => None,
    }
}
fn dispatch_ops_cli(cmd: &str, rest: &[String], args: &[String]) -> Result<()> {
    match cmd {
        "batch" => crate::batch::cli(rest),
        "project" => crate::project_contract::cli(rest),
        "tool-policy" => crate::tool_policy::cli(rest),
        "trace" => crate::trace::cli(rest),
        "trust-check" => crate::trust::cli(rest),
        _ => lifecycle_cli(args),
    }
}
fn lifecycle_cli(args: &[String]) -> Result<()> {
    match args {
        [cmd] => single(cmd),
        [cmd, config, root] if cmd == "launch" => print(&launch_native(
            read_config(Path::new(config))?,
            Path::new(root),
        )?),
        [cmd, root] => print(&operate(cmd, Path::new(root))?),
        _ => Err(TOP_USAGE.into()),
    }
}
fn single(command: &str) -> Result<()> {
    match command {
        "--version" => println!("crewmoor {}", env!("CARGO_PKG_VERSION")),
        "--help" | "-h" => println!("{TOP_USAGE}"),
        _ => return Err("unknown command".into()),
    }
    Ok(())
}
fn print(record: &Record) -> Result<()> {
    let encoded = serde_json::to_string_pretty(record)?;
    println!("{encoded}");
    Ok(())
}
pub fn verified_process(record: &Record) -> Result<()> {
    process::same_as(
        "Agent",
        record
            .agent_process
            .as_ref()
            .ok_or("agent process unknown")?,
    )
}
