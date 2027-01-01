//! Short-lived one-shot `CMRA` v1 client with strict deadline timeout and
//! zombie-free subprocess reaping (zero persistent daemon).

use super::RattleAuthorityError;
use super::codec::{
    Decoder, MAX_FRAME_LEN, encode_batch_request, unwrap_response_body, validate_handshake_ack,
};
use super::spawn::spawn_authority_process;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::process::{ChildStdin, ChildStdout};

/// Default single-invocation timeout for one-shot `CMRA` v1 batch calls.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// Configuration for executing one-shot `CMRA` v1 framed RPC batches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RattleAuthorityClient {
    path: PathBuf,
    expected_sha256: Option<String>,
    timeout: Duration,
}

impl RattleAuthorityClient {
    pub fn new(path: PathBuf, expected_sha256: Option<String>) -> Self {
        Self::with_timeout(path, expected_sha256, DEFAULT_RPC_TIMEOUT)
    }

    pub fn with_timeout(path: PathBuf, expected_sha256: Option<String>, timeout: Duration) -> Self {
        Self {
            path,
            expected_sha256,
            timeout,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn expected_sha256(&self) -> Option<&str> {
        self.expected_sha256.as_deref()
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Launches one verified sealed-`memfd` authority subprocess, sends one
    /// framed batch request, reads and validates the framed response, reaps
    /// the child process, and returns the decoded inner op response bytes.
    pub fn execute_batch(
        &self,
        ops_payload: &[u8],
        op_count: u16,
    ) -> Result<Vec<u8>, RattleAuthorityError> {
        let frame = encode_batch_request(ops_payload, op_count)?;
        self.spawn_and_run(&frame, op_count)
    }

    fn spawn_and_run(&self, frame: &[u8], op_count: u16) -> Result<Vec<u8>, RattleAuthorityError> {
        let child = spawn_authority_process(&self.path, self.expected_sha256.as_deref())?;
        run_child_one_shot(child, frame, op_count, self.timeout)
    }

    /// Executes a single-op batch and decodes its exact response payload.
    pub fn call_single<T>(
        &self,
        op_bytes: &[u8],
        decode: impl FnOnce(&mut Decoder<'_>) -> Result<T, RattleAuthorityError>,
    ) -> Result<T, RattleAuthorityError> {
        let body = self.execute_batch(op_bytes, 1)?;
        decode_single_response(&body, decode)
    }
}

/// Decodes a single-op response body and verifies no trailing bytes remain.
pub fn decode_single_response<T>(
    body: &[u8],
    decode: impl FnOnce(&mut Decoder<'_>) -> Result<T, RattleAuthorityError>,
) -> Result<T, RattleAuthorityError> {
    let mut dec = Decoder::new(body);
    let value = decode(&mut dec)?;
    dec.ensure_eof()?;
    Ok(value)
}

/// Runs a one-shot `CMRA` v1 framed exchange against an already-spawned child
/// process, enforcing the deadline timeout and guaranteeing reaping on every path.
pub fn run_child_one_shot(
    mut child: Child,
    request_frame: &[u8],
    expected_ops: u16,
    timeout: Duration,
) -> Result<Vec<u8>, RattleAuthorityError> {
    let Some((stdin, stdout)) = take_stdio(&mut child) else {
        kill_and_reap(&mut child);
        return Err(RattleAuthorityError::ProtocolViolation(
            "failed to capture child stdio pipes".into(),
        ));
    };
    let deadline = Instant::now() + timeout;
    let outcome = exchange_and_reap(
        &mut child,
        stdin,
        stdout,
        request_frame,
        expected_ops,
        deadline,
        timeout,
    );
    if outcome.is_err() {
        kill_and_reap(&mut child);
    }
    outcome
}

fn take_stdio(child: &mut Child) -> Option<(std::process::ChildStdin, std::process::ChildStdout)> {
    let stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    Some((stdin, stdout))
}

fn exchange_and_reap(
    child: &mut Child,
    stdin: std::process::ChildStdin,
    stdout: std::process::ChildStdout,
    request_frame: &[u8],
    expected_ops: u16,
    deadline: Instant,
    timeout: Duration,
) -> Result<Vec<u8>, RattleAuthorityError> {
    let resp_body = exchange_pipes(stdin, stdout, request_frame, deadline, timeout)?;
    let status = wait_child_deadline(child, deadline, timeout)?;
    require_clean_exit(status)?;
    let inner = unwrap_response_body(&resp_body, expected_ops)?;
    Ok(inner.to_vec())
}

fn require_clean_exit(status: ExitStatus) -> Result<(), RattleAuthorityError> {
    if !status.success() {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "rattle authority exited with non-zero status: {status}"
        )));
    }
    Ok(())
}

fn wait_child_deadline(
    child: &mut Child,
    deadline: Instant,
    timeout: Duration,
) -> Result<ExitStatus, RattleAuthorityError> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(RattleAuthorityError::Timeout { timeout });
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "linux")]
fn set_nonblocking(fd: i32) -> io::Result<()> {
    // SAFETY: `fd` is a valid open pipe file descriptor; F_GETFL/F_SETFL set O_NONBLOCK.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a valid open pipe file descriptor.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn poll_fd(
    fd: i32,
    events: i16,
    deadline: Instant,
    timeout: Duration,
) -> Result<(), RattleAuthorityError> {
    loop {
        if Instant::now() >= deadline {
            return Err(RattleAuthorityError::Timeout { timeout });
        }
        let rem_ms = remaining_poll_ms(deadline);
        let mut pfd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        // SAFETY: `pfd` points to one valid `pollfd` struct.
        let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if rc > 0 {
            return Ok(());
        }
        if rc == 0 {
            return Err(RattleAuthorityError::Timeout { timeout });
        }
        retry_or_io_err(io::Error::last_os_error())?;
    }
}

#[cfg(target_os = "linux")]
fn remaining_poll_ms(deadline: Instant) -> i32 {
    let rem = deadline.saturating_duration_since(Instant::now());
    i32::try_from(rem.as_millis()).unwrap_or(i32::MAX)
}

#[cfg(target_os = "linux")]
fn retry_or_io_err(err: io::Error) -> Result<(), RattleAuthorityError> {
    if err.kind() == io::ErrorKind::Interrupted {
        return Ok(());
    }
    Err(RattleAuthorityError::Io(err))
}

fn exchange_pipes(
    stdin: std::process::ChildStdin,
    stdout: std::process::ChildStdout,
    request_frame: &[u8],
    deadline: Instant,
    timeout: Duration,
) -> Result<Vec<u8>, RattleAuthorityError> {
    #[cfg(target_os = "linux")]
    {
        let mut stdin = stdin;
        let mut stdout = stdout;
        set_nonblocking(stdin.as_raw_fd())?;
        set_nonblocking(stdout.as_raw_fd())?;
        write_all_deadline(&mut stdin, request_frame, deadline, timeout)?;
        drop(stdin);
        read_framed_response(&mut stdout, deadline, timeout)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (stdin, stdout, request_frame, deadline, timeout);
        Err(RattleAuthorityError::ProtocolViolation(
            "rattle authority pipe exchange is only supported on Linux".into(),
        ))
    }
}

#[cfg(target_os = "linux")]
fn write_all_deadline(
    stdin: &mut ChildStdin,
    data: &[u8],
    deadline: Instant,
    timeout: Duration,
) -> Result<(), RattleAuthorityError> {
    let mut written = 0usize;
    while written < data.len() {
        poll_fd(stdin.as_raw_fd(), libc::POLLOUT, deadline, timeout)?;
        written += write_once(stdin, &data[written..])?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn write_once(stdin: &mut impl Write, chunk: &[u8]) -> Result<usize, RattleAuthorityError> {
    match stdin.write(chunk) {
        Ok(0) => Err(RattleAuthorityError::Io(io::Error::from(
            io::ErrorKind::WriteZero,
        ))),
        Ok(n) => Ok(n),
        Err(err) if is_retryable(&err) => Ok(0),
        Err(err) => Err(RattleAuthorityError::Io(err)),
    }
}

#[cfg(target_os = "linux")]
fn read_framed_response(
    stdout: &mut ChildStdout,
    deadline: Instant,
    timeout: Duration,
) -> Result<Vec<u8>, RattleAuthorityError> {
    let mut ack = [0u8; 8];
    read_exact_deadline(stdout, &mut ack, deadline, timeout)?;
    validate_handshake_ack(&ack)?;
    let mut len_buf = [0u8; 4];
    read_exact_deadline(stdout, &mut len_buf, deadline, timeout)?;
    let resp_len = validate_resp_len(u32::from_le_bytes(len_buf))?;
    let mut body = vec![0u8; resp_len];
    read_exact_deadline(stdout, &mut body, deadline, timeout)?;
    ensure_stdout_eof(stdout, deadline, timeout)?;
    Ok(body)
}

#[cfg(target_os = "linux")]
fn ensure_stdout_eof(
    stdout: &mut ChildStdout,
    deadline: Instant,
    timeout: Duration,
) -> Result<(), RattleAuthorityError> {
    loop {
        poll_fd(stdout.as_raw_fd(), libc::POLLIN, deadline, timeout)?;
        if read_eof_probe(stdout)? {
            return Ok(());
        }
    }
}

#[cfg(target_os = "linux")]
fn read_eof_probe(stdout: &mut impl Read) -> Result<bool, RattleAuthorityError> {
    let mut probe = [0u8; 1];
    match stdout.read(&mut probe) {
        Ok(0) => Ok(true),
        Ok(_) => Err(RattleAuthorityError::ProtocolViolation(
            "unexpected trailing bytes after response frame".into(),
        )),
        Err(err) if is_retryable(&err) => Ok(false),
        Err(err) => Err(RattleAuthorityError::Io(err)),
    }
}

#[cfg(target_os = "linux")]
fn read_exact_deadline(
    stdout: &mut ChildStdout,
    dst: &mut [u8],
    deadline: Instant,
    timeout: Duration,
) -> Result<(), RattleAuthorityError> {
    let mut filled = 0usize;
    while filled < dst.len() {
        poll_fd(stdout.as_raw_fd(), libc::POLLIN, deadline, timeout)?;
        filled += read_once(stdout, &mut dst[filled..])?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn read_once(stdout: &mut impl Read, dst: &mut [u8]) -> Result<usize, RattleAuthorityError> {
    match stdout.read(dst) {
        Ok(0) => Err(RattleAuthorityError::Io(io::Error::from(
            io::ErrorKind::UnexpectedEof,
        ))),
        Ok(n) => Ok(n),
        Err(err) if is_retryable(&err) => Ok(0),
        Err(err) => Err(RattleAuthorityError::Io(err)),
    }
}

#[cfg(target_os = "linux")]
fn is_retryable(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

fn validate_resp_len(raw: u32) -> Result<usize, RattleAuthorityError> {
    let len = raw as usize;
    if !(2..=MAX_FRAME_LEN).contains(&len) {
        return Err(RattleAuthorityError::ProtocolViolation(format!(
            "invalid response frame length {len}"
        )));
    }
    Ok(len)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::authority::codec;

    struct ScriptedIo(Option<io::ErrorKind>, usize);
    impl Write for ScriptedIo {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            match self.0 {
                Some(kind) => Err(io::Error::from(kind)),
                None => Ok(self.1),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Read for ScriptedIo {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            match self.0 {
                Some(kind) => Err(io::Error::from(kind)),
                None => Ok(self.1),
            }
        }
    }

    #[test]
    fn io_helpers_cover_retry_eof_zero_and_hard_errors() {
        assert_eq!(write_once(&mut ScriptedIo(None, 3), b"abc").ok(), Some(3));
        assert_eq!(
            write_once(&mut ScriptedIo(Some(io::ErrorKind::WouldBlock), 0), b"a").ok(),
            Some(0)
        );
        assert!(write_once(&mut ScriptedIo(None, 0), b"a").is_err());
        assert!(write_once(&mut ScriptedIo(Some(io::ErrorKind::BrokenPipe), 0), b"a").is_err());

        let mut dst = [0u8; 4];
        assert_eq!(read_once(&mut ScriptedIo(None, 2), &mut dst).ok(), Some(2));
        assert_eq!(
            read_once(
                &mut ScriptedIo(Some(io::ErrorKind::Interrupted), 0),
                &mut dst
            )
            .ok(),
            Some(0)
        );
        assert!(read_once(&mut ScriptedIo(None, 0), &mut dst).is_err());
        assert!(
            read_once(
                &mut ScriptedIo(Some(io::ErrorKind::BrokenPipe), 0),
                &mut dst
            )
            .is_err()
        );

        assert_eq!(read_eof_probe(&mut ScriptedIo(None, 0)).ok(), Some(true));
        assert_eq!(
            read_eof_probe(&mut ScriptedIo(Some(io::ErrorKind::WouldBlock), 0)).ok(),
            Some(false)
        );
        assert!(read_eof_probe(&mut ScriptedIo(None, 1)).is_err());
        assert!(read_eof_probe(&mut ScriptedIo(Some(io::ErrorKind::BrokenPipe), 0)).is_err());

        assert!(retry_or_io_err(io::Error::from(io::ErrorKind::Interrupted)).is_ok());
        assert!(retry_or_io_err(io::Error::from(io::ErrorKind::BrokenPipe)).is_err());
        assert_eq!(
            decode_single_response(&[1], codec::dec_bool).ok(),
            Some(true)
        );
        assert!(decode_single_response(&[1, 0], codec::dec_bool).is_err());
        assert!(decode_single_response(&[9], codec::dec_bool).is_err());
        assert!(validate_resp_len(1).is_err());
        assert_eq!(validate_resp_len(2).ok(), Some(2));
        assert!(set_nonblocking(-1).is_err());
        assert!(poll_fd(-1, libc::POLLIN, Instant::now(), Duration::from_millis(1)).is_err());
    }
}
