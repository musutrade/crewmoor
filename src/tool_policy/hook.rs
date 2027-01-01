use super::launch::Snapshot;
use crate::{
    Result,
    config::AgentKind,
    feedback::{self, model},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Seek, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
const USAGE: &str = "usage: crewmoor tool-policy verify; legacy hook|bridge SNAPSHOT";

pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    if args == ["verify"] {
        return verify();
    }
    let [mode, path] = args else {
        return Err(USAGE.into());
    };
    if !matches!(mode.as_str(), "hook" | "bridge") {
        return Err("unknown tool-policy mode".into());
    }
    let result = legacy(Path::new(path), mode == "bridge");
    let output = match result {
        Ok(output) => output,
        Err(error) => denial(mode == "bridge", &error.to_string()),
    };
    println!("{output}");
    Ok(())
}
fn input() -> Result<Value> {
    let bytes = crate::fs_util::read_bounded(std::io::stdin(), 1_048_576, "tool input")?;
    Ok(serde_json::from_slice(&bytes)?)
}
fn verify() -> Result<()> {
    let path =
        std::env::var_os("TOOL_RULE_HOOK_CONTEXT").ok_or("trusted role context path missing")?;
    let snapshot: Snapshot = serde_json::from_slice(&fs::read(path)?)?;
    let value = input()?;
    let bridge = value["bridge"].as_bool().ok_or("verifier mode missing")?;
    role_identity(&snapshot)?;
    session_identity(&snapshot, &value["input"], bridge, false)?;
    println!(
        "{}",
        json!({"context":format!("role={} instance={}",snapshot.context.registration.role,snapshot.context.instance)})
    );
    Ok(())
}
fn legacy(path: &Path, bridge: bool) -> Result<Value> {
    let mut value: Value = serde_json::from_slice(&fs::read(path)?)?;
    let snapshot: Snapshot = serde_json::from_value(value.clone())?;
    let input = input()?;
    identity(&snapshot, &input, bridge)?;
    let checker = legacy_checker()?;
    let policy = value["policy"]
        .as_object_mut()
        .ok_or("legacy policy missing")?;
    policy.remove("checker");
    policy.insert("base_dir".into(), json!(snapshot.context.registration.cwd));
    let mut command = Command::new(checker);
    command.arg(if bridge {
        "compat-bridge"
    } else {
        "compat-hook"
    });
    forward(
        command,
        &json!({"policy":policy,"input":input,"context":format!("role={} instance={}",snapshot.context.registration.role,snapshot.context.instance)}),
    )
}
fn legacy_checker() -> Result<std::ffi::OsString> {
    let checker = std::env::var_os("TOOL_RULE_HOOK_EXECUTABLE").ok_or("legacy tool-policy requires explicit TOOL_RULE_HOOK_EXECUTABLE absolute path; install the independent package and migrate new role configuration")?;
    crate::config::absolute(Path::new(&checker))?;
    Ok(checker)
}
#[derive(Debug)]
pub(super) struct RawOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
}
pub(super) fn forward(command: Command, value: &Value) -> Result<Value> {
    let raw = run_raw(command, value)?;
    if !raw.success {
        return Err(checker_error(&raw.stderr).into());
    }
    Ok(serde_json::from_slice(&raw.stdout)?)
}
pub(super) fn run_raw(command: Command, value: &Value) -> Result<RawOutput> {
    let (mut child, mut stdout, mut stderr) = legacy_io(command, value)?;
    let status = wait_status(&mut child, Duration::from_secs(6))?;
    let out = read_output_file(&mut stdout, 1_048_576, "checker output")?;
    let err = read_output_file(&mut stderr, 65_536, "checker stderr")?;
    Ok(RawOutput {
        success: status.success(),
        stdout: out,
        stderr: String::from_utf8_lossy(&err).trim().into(),
    })
}

type PipeReceiver = mpsc::Receiver<std::result::Result<Vec<u8>, String>>;

/// Run an external checker over OS pipes only (zero tempfiles, works when `TMPDIR` is unusable).
pub(super) fn run_raw_piped(command: Command, value: &Value) -> Result<RawOutput> {
    run_raw_piped_within(command, value, Duration::from_secs(6))
}

fn run_raw_piped_within(command: Command, value: &Value, limit: Duration) -> Result<RawOutput> {
    let deadline = Instant::now() + limit;
    let input = serde_json::to_vec(value)?;
    let (mut child, out_rx, err_rx) = spawn_piped_child(command)?;
    let written = write_pipe_stdin(child.stdin.take(), &input);
    finish_piped(&mut child, written, out_rx, err_rx, deadline)
}

fn spawn_piped_child(
    mut command: Command,
) -> Result<(std::process::Child, PipeReceiver, PipeReceiver)> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let out_rx = spawn_pipe_reader(child.stdout.take(), 1_048_576, "checker output")?;
    let err_rx = spawn_pipe_reader(child.stderr.take(), 65_536, "checker stderr")?;
    Ok((child, out_rx, err_rx))
}

fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    pipe: Option<R>,
    limit: u64,
    label: &'static str,
) -> Result<PipeReceiver> {
    let reader = pipe.ok_or("checker output pipe missing")?;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = crate::fs_util::read_bounded(reader, limit, label).map_err(|e| e.to_string());
        let _ = tx.send(result);
    });
    Ok(rx)
}

fn write_pipe_stdin(stdin: Option<std::process::ChildStdin>, bytes: &[u8]) -> Result<()> {
    let mut pipe = stdin.ok_or("checker stdin pipe missing")?;
    match pipe.write_all(bytes) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn finish_piped(
    child: &mut std::process::Child,
    written: Result<()>,
    out_rx: PipeReceiver,
    err_rx: PipeReceiver,
    deadline: Instant,
) -> Result<RawOutput> {
    let status = wait_status_until(child, deadline);
    let out = recv_pipe_reader(&out_rx, deadline);
    let err = recv_pipe_reader(&err_rx, deadline);
    build_piped_output(written, status, out, err)
}

fn build_piped_output(
    written: Result<()>,
    status: Result<std::process::ExitStatus>,
    out: Result<Vec<u8>>,
    err: Result<Vec<u8>>,
) -> Result<RawOutput> {
    let status = status?;
    written?;
    Ok(RawOutput {
        success: status.success(),
        stdout: out?,
        stderr: String::from_utf8_lossy(&err?).trim().into(),
    })
}

fn recv_pipe_reader(rx: &PipeReceiver, deadline: Instant) -> Result<Vec<u8>> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let result = rx
        .recv_timeout(remaining)
        .map_err(|_| "checker pipe reader timed out")?;
    result.map_err(Into::into)
}
fn read_output_file(file: &mut std::fs::File, limit: u64, label: &str) -> Result<Vec<u8>> {
    file.rewind()?;
    crate::fs_util::read_bounded(file, limit, label)
}
fn checker_error(stderr: &str) -> String {
    if stderr.is_empty() {
        "independent checker failed".into()
    } else {
        format!("independent checker failed: {stderr}")
    }
}
fn legacy_io(
    mut command: Command,
    value: &Value,
) -> Result<(std::process::Child, std::fs::File, std::fs::File)> {
    let stdin = write_stdin_file(value)?;
    let (stdout, stderr) = open_pipe_pair()?;
    let child = command
        .stdin(Stdio::from(stdin))
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    Ok((child, stdout, stderr))
}
fn write_stdin_file(value: &Value) -> Result<std::fs::File> {
    let mut stdin = tempfile::tempfile()?;
    stdin.write_all(&serde_json::to_vec(value)?)?;
    stdin.rewind()?;
    Ok(stdin)
}
fn open_pipe_pair() -> Result<(std::fs::File, std::fs::File)> {
    Ok((tempfile::tempfile()?, tempfile::tempfile()?))
}
fn wait_status(
    child: &mut std::process::Child,
    limit: Duration,
) -> Result<std::process::ExitStatus> {
    wait_status_until(child, Instant::now() + limit)
}
fn wait_status_until(
    child: &mut std::process::Child,
    deadline: Instant,
) -> Result<std::process::ExitStatus> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            reap_timeout(child);
            return Err("independent checker timed out".into());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
#[cfg(test)]
fn wait_within(child: &mut std::process::Child, limit: Duration) -> Result<()> {
    let status = wait_status(child, limit)?;
    if !status.success() {
        return Err("independent checker failed".into());
    }
    Ok(())
}
fn reap_timeout(child: &mut std::process::Child) {
    let _ = child.kill();
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while std::time::Instant::now() < deadline && child.try_wait().ok().flatten().is_none() {
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn denial(bridge: bool, reason: &str) -> Value {
    let reason = format!("Tool rule hook adapter: denied; {reason}");
    if bridge {
        json!({"decision":"deny","reason":reason,"unresolved":true})
    } else {
        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}})
    }
}
fn identity(snapshot: &Snapshot, input: &Value, bridge: bool) -> Result<()> {
    role_identity(snapshot)?;
    session_identity(snapshot, input, bridge, true)
}
fn role_identity(snapshot: &Snapshot) -> Result<()> {
    let expected = &snapshot.context;
    let marker = std::env::var(feedback::INSTANCE_ENV)?;
    if marker != expected.instance {
        return Err("role instance mismatch".into());
    }
    let actual = model::load_for_agent(&snapshot.registry, &marker, &expected.registration.agent)?;
    if actual != *expected {
        return Err("registered role identity changed".into());
    }
    feedback::require_unchanged(&snapshot.registry, expected)?;
    Ok(())
}
fn session_identity(
    snapshot: &Snapshot,
    input: &Value,
    bridge: bool,
    require_event_instance: bool,
) -> Result<()> {
    let expected = &snapshot.context;
    let session = feedback::registered_session(&snapshot.registry, expected)?
        .ok_or("native SessionStart/session association missing")?;
    let field = match expected.registration.agent {
        AgentKind::OpenCode => "sessionID",
        AgentKind::Antigravity => "conversationId",
        _ => "session_id",
    };
    if input[field].as_str() != Some(&session) {
        return Err("native tool session mismatch".into());
    }
    event_identity(expected, input, bridge, require_event_instance)
}
fn event_identity(
    expected: &feedback::Context,
    input: &Value,
    bridge: bool,
    require_event_instance: bool,
) -> Result<()> {
    if expected.registration.agent == AgentKind::Codex {
        verify_codex_root_caller(input)?;
    }
    if bridge
        && require_event_instance
        && input["instance"].as_str() != Some(expected.instance.as_str())
    {
        return Err("bridge instance mismatch".into());
    }
    if bridge != (expected.registration.agent == AgentKind::OpenCode) {
        return Err("tool hook agent kind mismatch".into());
    }
    Ok(())
}

fn verify_codex_root_caller(input: &Value) -> Result<()> {
    let has_agent_id = input.get("agent_id").is_some_and(|id| !id.is_null());
    let admission = crate::authority::runtime::decide_session_admission(
        crate::decisions::policy_kernel::SessionAdmissionFacts {
            host: crate::decisions::policy_kernel::SessionHost::Codex,
            store_has_codex_bindings: true,
            binding_found: true,
            binding_ended: false,
            directory_matches: true,
            workspace_matches: true,
            cross_tree_or_inherited: false,
            has_agent_id,
            has_rules: true,
            has_policy: true,
            has_unsupported_workspace: false,
        },
    )?;
    if admission == crate::decisions::policy_kernel::SessionAdmission::DenySubagent {
        return Err("native Codex child caller is not this registered root role".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_within_kills_and_reaps_timed_out_child() {
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let err = wait_within(&mut child, Duration::from_millis(10)).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
    }

    #[test]
    fn run_raw_piped_bounds_pipe_reader_when_grandchild_holds_stdout_open() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "sleep 2 & echo '{}'"]);
        let started = Instant::now();
        let err = run_raw_piped_within(cmd, &json!({}), Duration::from_millis(150))
            .unwrap_err()
            .to_string();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(err.contains("timed out"), "{err}");
    }
}
