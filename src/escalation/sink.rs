//! Failure-isolated, bounded-timeout one-shot external command escalation sink.
//!
//! Executes the configured `argv` directly with zero shell interpolation, writes structured
//! escalation JSON to child stdin, enforces a bounded wall-clock timeout with guaranteed
//! process-group + child `SIGKILL` and `wait` cleanup, and never fails or reverses primary actions.

use super::{EscalationRecord, EscalationSinkConfig, SinkDeliveryStatus, SinkResultRecord, now_ms};
use std::{
    io::Write,
    os::unix::process::CommandExt,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

const MAX_DETAIL_LEN: usize = 256;

/// Execute one bounded external sink command and return its audit outcome without failing.
pub fn deliver(config: &EscalationSinkConfig, record: &EscalationRecord) -> SinkResultRecord {
    let attempted_ms = now_ms().unwrap_or(0);
    match config {
        EscalationSinkConfig::Command { argv, timeout_ms } => {
            deliver_command(argv, *timeout_ms, record, attempted_ms)
        }
    }
}

fn deliver_command(
    argv: &[String],
    timeout_ms: u64,
    record: &EscalationRecord,
    attempted_ms: u64,
) -> SinkResultRecord {
    let Some(program) = argv.first() else {
        return make_result(
            &record.escalation_id,
            attempted_ms,
            SinkDeliveryStatus::SpawnError,
            None,
            Some("empty sink argv".into()),
        );
    };
    let Ok(payload) = encode_payload(record) else {
        return make_result(
            &record.escalation_id,
            attempted_ms,
            SinkDeliveryStatus::SpawnError,
            None,
            Some("failed to serialize escalation payload".into()),
        );
    };
    run_one_shot(
        &record.escalation_id,
        attempted_ms,
        program,
        &argv[1..],
        &payload,
        Duration::from_millis(timeout_ms),
    )
}

fn encode_payload(record: &EscalationRecord) -> crate::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn run_one_shot(
    escalation_id: &str,
    attempted_ms: u64,
    program: &str,
    args: &[String],
    payload: &[u8],
    timeout: Duration,
) -> SinkResultRecord {
    let mut child = match spawn_isolated(program, args) {
        Ok(child) => child,
        Err(err) => {
            return make_result(
                escalation_id,
                attempted_ms,
                SinkDeliveryStatus::SpawnError,
                None,
                Some(truncate_detail(&err.to_string())),
            );
        }
    };
    let writer = spawn_stdin_writer(child.stdin.take(), payload.to_vec());
    let outcome = wait_bounded(escalation_id, attempted_ms, &mut child, timeout);
    if let Some(handle) = writer {
        let _ = handle.join();
    }
    outcome
}

fn spawn_isolated(program: &str, args: &[String]) -> std::io::Result<Child> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    cmd.spawn()
}

fn spawn_stdin_writer(
    stdin: Option<std::process::ChildStdin>,
    payload: Vec<u8>,
) -> Option<std::thread::JoinHandle<()>> {
    let mut pipe = stdin?;
    Some(std::thread::spawn(move || {
        let _ = pipe.write_all(&payload);
    }))
}

fn wait_bounded(
    escalation_id: &str,
    attempted_ms: u64,
    child: &mut Child,
    timeout: Duration,
) -> SinkResultRecord {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return classify_exit(escalation_id, attempted_ms, status),
            Ok(None) if Instant::now() >= deadline => {
                kill_and_reap(child);
                return make_result(
                    escalation_id,
                    attempted_ms,
                    SinkDeliveryStatus::TimedOut,
                    None,
                    Some(format!("sink timed out after {}ms", timeout.as_millis())),
                );
            }
            Ok(None) => sleep_slice(deadline),
            Err(err) => {
                kill_and_reap(child);
                return make_result(
                    escalation_id,
                    attempted_ms,
                    SinkDeliveryStatus::Failed,
                    None,
                    Some(truncate_detail(&err.to_string())),
                );
            }
        }
    }
}

fn sleep_slice(deadline: Instant) {
    let rem = deadline.saturating_duration_since(Instant::now());
    let nap = rem.min(Duration::from_millis(5));
    if !nap.is_zero() {
        std::thread::sleep(nap);
    }
}

fn classify_exit(escalation_id: &str, attempted_ms: u64, status: ExitStatus) -> SinkResultRecord {
    if status.success() {
        return make_result(
            escalation_id,
            attempted_ms,
            SinkDeliveryStatus::Delivered,
            status.code(),
            None,
        );
    }
    let detail = match status.code() {
        Some(code) => format!("sink exited with status {code}"),
        None => "sink terminated by signal".into(),
    };
    make_result(
        escalation_id,
        attempted_ms,
        SinkDeliveryStatus::Failed,
        status.code(),
        Some(detail),
    )
}

fn kill_and_reap(child: &mut Child) {
    if let Ok(pgid) = i32::try_from(child.id()) {
        // SAFETY: `child` was spawned with `process_group(0)`, so `-pgid` targets only this sink process group.
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn make_result(
    escalation_id: &str,
    attempted_ms: u64,
    status: SinkDeliveryStatus,
    exit_code: Option<i32>,
    detail: Option<String>,
) -> SinkResultRecord {
    SinkResultRecord {
        escalation_id: escalation_id.to_owned(),
        attempted_ms,
        status,
        exit_code,
        detail,
    }
}

fn truncate_detail(raw: &str) -> String {
    raw.chars().take(MAX_DETAIL_LEN).collect()
}
