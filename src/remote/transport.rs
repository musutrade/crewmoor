//! Zero-daemon single-shot remote transport (`file://` in-process and `ssh://` bounded subprocess).
//!
//! Enforces async stdin writer + bounded stdout/stderr readers + `process_group(0)` `SIGKILL`
//! + `wait()` cleanup on timeout, and strictly distinguishes pre-spawn refusal from post-spawn
//!   unconfirmed transport/receipt failures.

use super::{
    RemoteUnconfirmedError,
    receive::{ReceiveReceipt, RemoteIntakeRequest, handle_intake_path},
    uri::EndpointUri,
};
use crate::{Result, config::CURRENT_SCHEMA_VERSION, message::Native, transport::SpawnError};
use std::{
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Optional environment override pointing to an absolute executable SSH binary (primarily for tests).
pub const CREWMOOR_SSH_BIN_ENV: &str = "CREWMOOR_SSH_BIN";
pub const DEFAULT_REMOTE_TIMEOUT_MS: u64 = 15_000;
pub const MIN_REMOTE_TIMEOUT_MS: u64 = 100;
pub const MAX_REMOTE_TIMEOUT_MS: u64 = 120_000;
const MAX_RECEIPT_STDOUT_BYTES: u64 = 256 * 1024;
const MAX_STDERR_BYTES: u64 = 16 * 1024;

/// Transport seam for delivering one [`RemoteIntakeRequest`] to an [`EndpointUri`].
pub trait RemoteTransport {
    fn deliver(
        &self,
        endpoint: &EndpointUri,
        req: &RemoteIntakeRequest,
        timeout: Duration,
    ) -> Result<ReceiveReceipt>;
}

/// Default production transport: zero-overhead in-process `file://` and single-shot `ssh://`.
pub struct NativeRemoteTransport;

impl RemoteTransport for NativeRemoteTransport {
    fn deliver(
        &self,
        endpoint: &EndpointUri,
        req: &RemoteIntakeRequest,
        timeout: Duration,
    ) -> Result<ReceiveReceipt> {
        match endpoint {
            EndpointUri::File { path } => handle_intake_path(path, req, &Native),
            EndpointUri::Ssh { .. } => deliver_ssh(endpoint, req, timeout),
        }
    }
}

fn deliver_ssh(
    endpoint: &EndpointUri,
    req: &RemoteIntakeRequest,
    timeout: Duration,
) -> Result<ReceiveReceipt> {
    let connect_secs = timeout.as_secs().clamp(1, 30);
    let argv = endpoint.ssh_argv(connect_secs)?;
    let ssh_bin = resolve_ssh_binary()?;
    let payload = encode_request_payload(req)?;
    let output = run_ssh_bounded(&ssh_bin, &argv, &payload, timeout)?;
    decode_ssh_receipt(req, output)
}

fn resolve_ssh_binary() -> Result<PathBuf> {
    let Some(raw) = std::env::var_os(CREWMOOR_SSH_BIN_ENV) else {
        return Ok(PathBuf::from("ssh"));
    };
    let path = PathBuf::from(raw);
    if !path.is_absolute() || !crate::fs_util::is_executable(&path) {
        return Err(format!(
            "{CREWMOOR_SSH_BIN_ENV} must be an absolute executable path: {}",
            path.display()
        )
        .into());
    }
    Ok(path)
}

fn encode_request_payload(req: &RemoteIntakeRequest) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(req)?;
    bytes.push(b'\n');
    Ok(bytes)
}

struct SubprocessOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_ssh_bounded(
    program: &Path,
    argv: &[String],
    payload: &[u8],
    timeout: Duration,
) -> Result<SubprocessOutput> {
    let mut child = spawn_ssh_isolated(program, argv)?;
    let stdin_handle = spawn_stdin_writer(child.stdin.take(), payload.to_vec());
    let stdout_handle = spawn_bounded_reader(child.stdout.take(), MAX_RECEIPT_STDOUT_BYTES);
    let stderr_handle = spawn_bounded_reader(child.stderr.take(), MAX_STDERR_BYTES);
    let wait_res = wait_bounded(&mut child, timeout);
    let _ = stdin_handle.map(JoinHandle::join);
    let stdout = join_bytes(stdout_handle);
    let stderr = join_bytes(stderr_handle);
    let status = wait_res?;
    Ok(SubprocessOutput {
        status,
        stdout,
        stderr,
    })
}

fn spawn_ssh_isolated(program: &Path, argv: &[String]) -> Result<Child> {
    let mut cmd = Command::new(program);
    cmd.args(argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    cmd.spawn().map_err(|err| {
        Box::new(SpawnError::new(format!(
            "failed to spawn ssh transport ({}): {err}",
            program.display()
        ))) as Box<dyn std::error::Error>
    })
}

fn spawn_stdin_writer(
    stdin: Option<std::process::ChildStdin>,
    payload: Vec<u8>,
) -> Option<JoinHandle<()>> {
    let mut pipe = stdin?;
    Some(std::thread::spawn(move || {
        let _ = pipe.write_all(&payload);
    }))
}

fn spawn_bounded_reader<R: Read + Send + 'static>(
    stream: Option<R>,
    limit: u64,
) -> Option<JoinHandle<Vec<u8>>> {
    let reader = stream?;
    Some(std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.take(limit.saturating_add(1)).read_to_end(&mut buf);
        buf
    }))
}

fn join_bytes(handle: Option<JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle.and_then(|h| h.join().ok()).unwrap_or_default()
}

fn wait_bounded(child: &mut Child, timeout: Duration) -> Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() >= deadline => {
                kill_and_reap(child);
                return Err(Box::new(RemoteUnconfirmedError {
                    kind: "timeout",
                    detail: format!(
                        "ssh remote receive timed out after {}ms",
                        timeout.as_millis()
                    ),
                }));
            }
            Ok(None) => sleep_slice(deadline),
            Err(err) => {
                kill_and_reap(child);
                return Err(Box::new(RemoteUnconfirmedError {
                    kind: "remote_receipt_lost",
                    detail: format!("ssh wait error: {err}"),
                }));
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

fn kill_and_reap(child: &mut Child) {
    if let Ok(pgid) = i32::try_from(child.id()) {
        // SAFETY: `child` was spawned with `process_group(0)`, so `-pgid` targets only this SSH process group.
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn decode_ssh_receipt(
    req: &RemoteIntakeRequest,
    output: SubprocessOutput,
) -> Result<ReceiveReceipt> {
    if output.stdout.len() as u64 > MAX_RECEIPT_STDOUT_BYTES {
        return Err(Box::new(RemoteUnconfirmedError {
            kind: "remote_receipt_lost",
            detail: "remote receive stdout exceeded 256 KiB bound".into(),
        }));
    }
    match serde_json::from_slice::<ReceiveReceipt>(&output.stdout) {
        Ok(receipt) => validate_returned_receipt(req, receipt),
        Err(err) => Err(Box::new(RemoteUnconfirmedError {
            kind: "remote_receipt_lost",
            detail: format_missing_receipt_detail(output.status, &output.stderr, &err),
        })),
    }
}

fn validate_returned_receipt(
    req: &RemoteIntakeRequest,
    receipt: ReceiveReceipt,
) -> Result<ReceiveReceipt> {
    if !receipt_matches_request(req, &receipt) {
        return Err(Box::new(RemoteUnconfirmedError {
            kind: "remote_receipt_lost",
            detail: "remote receive receipt identity disagrees with sent request".into(),
        }));
    }
    Ok(receipt)
}

fn receipt_matches_request(req: &RemoteIntakeRequest, receipt: &ReceiveReceipt) -> bool {
    receipt_header_matches(req, receipt)
        && receipt_endpoints_match(req, receipt)
        && receipt_session_matches(req, receipt)
}

fn receipt_header_matches(req: &RemoteIntakeRequest, receipt: &ReceiveReceipt) -> bool {
    receipt.schema_version == CURRENT_SCHEMA_VERSION
        && receipt.binding_id == req.binding_id
        && receipt.message_id == req.message.id
        && receipt.business_completion == "unknown"
}

fn receipt_endpoints_match(req: &RemoteIntakeRequest, receipt: &ReceiveReceipt) -> bool {
    receipt.sender.host_id == req.sender.host_id
        && receipt.sender.role == req.sender.role
        && receipt.target.host_id == req.target.host_id
        && receipt.target.role == req.target.role
}

fn receipt_session_matches(req: &RemoteIntakeRequest, receipt: &ReceiveReceipt) -> bool {
    if !receipt.is_accepted() {
        return true;
    }
    match req.expected_session_ref.as_deref() {
        Some(expected) => receipt.target.session_ref.as_deref() == Some(expected),
        None => true,
    }
}

fn format_missing_receipt_detail(
    status: ExitStatus,
    stderr: &[u8],
    parse_err: &serde_json::Error,
) -> String {
    let code = status
        .code()
        .map_or_else(|| "signal".into(), |c| c.to_string());
    let err_snip: String = String::from_utf8_lossy(stderr)
        .trim()
        .chars()
        .take(160)
        .collect();
    if err_snip.is_empty() {
        format!("ssh exited ({code}) without valid ReceiveReceipt JSON ({parse_err})")
    } else {
        format!("ssh exited ({code}) without valid ReceiveReceipt JSON: {err_snip}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        message::Message,
        remote::{LogicalAddress, ReceiveStatus},
    };
    use std::os::unix::process::ExitStatusExt;

    fn sample_req() -> RemoteIntakeRequest {
        let msg = Message {
            id: "m-1".into(),
            from: "lead".into(),
            to: "worker".into(),
            from_host: Some("host-a".into()),
            to_host: Some("host-b".into()),
            from_session_ref: Some("s-a".into()),
            to_session_ref: Some("s-b".into()),
            reply_to: None,
            content: "body".into(),
            handoff: None,
            reply_by: None,
            sla_hint: None,
        };
        RemoteIntakeRequest {
            schema_version: CURRENT_SCHEMA_VERSION,
            binding_id: "b-1".into(),
            team: "alpha".into(),
            sender: LogicalAddress {
                host_id: "host-a".into(),
                role: "lead".into(),
                session_ref: Some("s-a".into()),
            },
            target: LogicalAddress {
                host_id: "host-b".into(),
                role: "worker".into(),
                session_ref: Some("s-b".into()),
            },
            expected_session_ref: Some("s-b".into()),
            payload_sha256: "0".repeat(64),
            auth_mac: None,
            message: msg,
        }
    }

    #[test]
    fn decode_ssh_receipt_rejects_oversize_mismatch_and_empty_stderr() {
        let req = sample_req();
        let ok_status = ExitStatus::from_raw(0);
        let huge = SubprocessOutput {
            status: ok_status,
            stdout: vec![b'x'; (MAX_RECEIPT_STDOUT_BYTES as usize) + 1],
            stderr: Vec::new(),
        };
        assert!(decode_ssh_receipt(&req, huge).is_err());

        let bad_json = SubprocessOutput {
            status: ExitStatus::from_raw(255 << 8),
            stdout: b"not-json".to_vec(),
            stderr: Vec::new(),
        };
        assert!(decode_ssh_receipt(&req, bad_json).is_err());

        let mismatched = ReceiveReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            recorded_ms: 1,
            binding_id: "other-binding".into(),
            message_id: "m-1".into(),
            sender: req.sender.clone(),
            target: req.target.clone(),
            status: ReceiveStatus::Accepted,
            deduplicated: false,
            transport: Some("accepted".into()),
            failure_kind: None,
            detail: None,
            business_completion: "unknown".into(),
        };
        assert!(validate_returned_receipt(&req, mismatched).is_err());

        let mut wrong_role = ReceiveReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            recorded_ms: 1,
            binding_id: req.binding_id.clone(),
            message_id: req.message.id.clone(),
            sender: req.sender.clone(),
            target: req.target.clone(),
            status: ReceiveStatus::Accepted,
            deduplicated: false,
            transport: Some("accepted".into()),
            failure_kind: None,
            detail: None,
            business_completion: "unknown".into(),
        };
        wrong_role.target.role = "other".into();
        assert!(validate_returned_receipt(&req, wrong_role).is_err());

        let mut wrong_completion = ReceiveReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            recorded_ms: 1,
            binding_id: req.binding_id.clone(),
            message_id: req.message.id.clone(),
            sender: req.sender.clone(),
            target: req.target.clone(),
            status: ReceiveStatus::Accepted,
            deduplicated: false,
            transport: Some("accepted".into()),
            failure_kind: None,
            detail: None,
            business_completion: "done".into(),
        };
        assert!(validate_returned_receipt(&req, wrong_completion.clone()).is_err());
        wrong_completion.business_completion = "unknown".into();
        wrong_completion.target.session_ref = Some("s-other".into());
        assert!(validate_returned_receipt(&req, wrong_completion).is_err());
    }
}
