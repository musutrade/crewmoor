use crate::{Result, failure::NativeFailure};
use std::{
    io::{ErrorKind, Read, Seek, Write},
    os::fd::{AsRawFd, RawFd},
    process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Output, Stdio},
    time::{Duration, Instant},
};

const PIPE_LIMIT: usize = 8 * 1024 * 1024;

/// Failure before the child CLI process was spawned; nothing could have been submitted.
#[derive(Debug)]
pub struct SpawnError(Box<dyn std::error::Error>);
impl SpawnError {
    pub fn new(error: impl Into<Box<dyn std::error::Error>>) -> Self {
        Self(error.into())
    }
}
impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}
impl std::error::Error for SpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

pub fn output(cmd: &mut Command, limit: Duration) -> Result<Output> {
    let (mut child, mut stdout, mut stderr) = spawn_child(cmd).map_err(SpawnError)?;
    let status = wait(&mut child, limit)?;
    let out = snapshot(&mut stdout)?;
    let err = snapshot(&mut stderr)?;
    Ok(Output {
        status,
        stdout: out,
        stderr: err,
    })
}
/// Capture child stdout/stderr via non-blocking OS pipes under one shared deadline,
/// with zero temporary files or `TMPDIR` dependency and no post-spawn `thread::spawn`.
/// Only `cmd.spawn()` failure is returned as `SpawnError`.
pub fn output_piped(cmd: &mut Command, limit: Duration) -> Result<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| SpawnError(error.into()))?;
    collect_piped(&mut child, limit)
}
/// Same as [`output_piped`], writing a small stdin payload (e.g. PreToolUse JSON) and
/// closing stdin before draining stdout/stderr under one shared deadline.
pub fn output_piped_with_stdin(
    cmd: &mut Command,
    stdin_bytes: &[u8],
    limit: Duration,
) -> Result<Output> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| SpawnError(error.into()))?;
    if let Some(mut stdin) = child.stdin.take()
        && let Err(error) = stdin.write_all(stdin_bytes)
    {
        reap_child(&mut child);
        return Err(error.into());
    }
    collect_piped(&mut child, limit)
}
fn collect_piped(child: &mut Child, limit: Duration) -> Result<Output> {
    let result = run_piped(child, limit);
    if result.is_err() {
        reap_child(child);
    }
    result
}
fn run_piped(child: &mut Child, limit: Duration) -> Result<Output> {
    let mut io = PipedIo::open(child)?;
    let status = pump_pipes(child, &mut io, Instant::now() + limit)?;
    Ok(Output {
        status,
        stdout: io.out.buf,
        stderr: io.err.buf,
    })
}
struct PipedIo {
    out: PipeBuf<ChildStdout>,
    err: PipeBuf<ChildStderr>,
}
impl PipedIo {
    fn open(child: &mut Child) -> Result<Self> {
        Ok(Self {
            out: open_pipe(child.stdout.take(), "native CLI stdout pipe missing")?,
            err: open_pipe(child.stderr.take(), "native CLI stderr pipe missing")?,
        })
    }
    fn drain(&mut self) -> Result<bool> {
        let out = self.out.drain()?;
        let err = self.err.drain()?;
        Ok(out || err)
    }
    fn is_closed(&self) -> bool {
        self.out.reader.is_none() && self.err.reader.is_none()
    }
}
fn open_pipe<R: AsRawFd>(pipe: Option<R>, label: &str) -> Result<PipeBuf<R>> {
    let reader = pipe.ok_or(label)?;
    set_nonblocking(reader.as_raw_fd())?;
    Ok(PipeBuf {
        reader: Some(reader),
        buf: Vec::new(),
    })
}
struct PipeBuf<R> {
    reader: Option<R>,
    buf: Vec<u8>,
}
enum ReadStep {
    Bytes(usize),
    Eof,
    WouldBlock,
}
impl<R: Read> PipeBuf<R> {
    fn drain(&mut self) -> Result<bool> {
        let mut progressed = false;
        while self.reader.is_some() {
            if !self.read_once()? {
                return Ok(progressed);
            }
            progressed = true;
        }
        Ok(progressed)
    }
    fn read_once(&mut self) -> Result<bool> {
        let mut chunk = [0u8; 8192];
        let step = match self.reader.as_mut() {
            Some(reader) => read_nonblocking(reader, &mut chunk)?,
            None => return Ok(false),
        };
        self.apply_step(step, &chunk)
    }
    fn apply_step(&mut self, step: ReadStep, chunk: &[u8]) -> Result<bool> {
        match step {
            ReadStep::Bytes(n) => append_bounded(&mut self.buf, &chunk[..n]).map(|()| true),
            ReadStep::Eof => {
                self.reader = None;
                Ok(true)
            }
            ReadStep::WouldBlock => Ok(false),
        }
    }
}
fn read_nonblocking(reader: &mut impl Read, chunk: &mut [u8]) -> Result<ReadStep> {
    match reader.read(chunk) {
        Ok(0) => Ok(ReadStep::Eof),
        Ok(n) => Ok(ReadStep::Bytes(n)),
        Err(error) => classify_read_error(error),
    }
}
fn classify_read_error(error: std::io::Error) -> Result<ReadStep> {
    match error.kind() {
        ErrorKind::WouldBlock => Ok(ReadStep::WouldBlock),
        ErrorKind::Interrupted => Ok(ReadStep::Bytes(0)),
        _ => Err(error.into()),
    }
}
fn append_bounded(buf: &mut Vec<u8>, chunk: &[u8]) -> Result<()> {
    if buf.len().saturating_add(chunk.len()) > PIPE_LIMIT {
        return Err(format!("native CLI output exceeds {PIPE_LIMIT} bytes").into());
    }
    buf.extend_from_slice(chunk);
    Ok(())
}
fn set_nonblocking(fd: RawFd) -> Result<()> {
    // SAFETY: fcntl(F_GETFL/F_SETFL, O_NONBLOCK) operates on our owned pipe read fd.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
fn pump_pipes(child: &mut Child, io: &mut PipedIo, deadline: Instant) -> Result<ExitStatus> {
    let mut status = None;
    loop {
        let progressed = drain_step(child, io, &mut status)?;
        if let Some(finished) = finished_status(status, io) {
            return Ok(finished);
        }
        step_deadline(child.id(), progressed, deadline)?;
    }
}
fn drain_step(
    child: &mut Child,
    io: &mut PipedIo,
    status: &mut Option<ExitStatus>,
) -> Result<bool> {
    let drained = io.drain()?;
    let polled = poll_status(child, io, status)?;
    Ok(drained || polled)
}
fn poll_status(
    child: &mut Child,
    io: &mut PipedIo,
    status: &mut Option<ExitStatus>,
) -> Result<bool> {
    if status.is_some() {
        return Ok(false);
    }
    *status = child.try_wait()?;
    if status.is_some() {
        return io.drain();
    }
    Ok(false)
}
fn finished_status(status: Option<ExitStatus>, io: &PipedIo) -> Option<ExitStatus> {
    if io.is_closed() { status } else { None }
}
fn step_deadline(pid: u32, progressed: bool, deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(timeout_error(pid));
    }
    if !progressed {
        wait_slice(deadline);
    }
    Ok(())
}
fn wait_slice(deadline: Instant) {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let nap = remaining.min(Duration::from_millis(5));
    if !nap.is_zero() {
        std::thread::sleep(nap);
    }
}
fn spawn_child(cmd: &mut Command) -> Result<(Child, std::fs::File, std::fs::File)> {
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    let child = cmd
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    Ok((child, stdout, stderr))
}
fn snapshot(file: &mut std::fs::File) -> Result<Vec<u8>> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    file.rewind()?;
    crate::fs_util::read_bounded(file, LIMIT, "native CLI output")
}
fn wait(child: &mut Child, limit: Duration) -> Result<ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if start.elapsed() >= limit {
            return timeout(child);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn timeout(child: &mut Child) -> Result<ExitStatus> {
    reap_child(child);
    Err(timeout_error(child.id()))
}
fn reap_child(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn timeout_error(pid: u32) -> Box<dyn std::error::Error> {
    NativeFailure {
        code: "timeout".into(),
        message: format!("owned CLI {pid} timed out; request outcome unknown; never resend"),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_read_error_handles_would_block_interrupted_and_other() {
        let wb = classify_read_error(std::io::Error::from(ErrorKind::WouldBlock)).unwrap();
        assert!(matches!(wb, ReadStep::WouldBlock));
        let intr = classify_read_error(std::io::Error::from(ErrorKind::Interrupted)).unwrap();
        assert!(matches!(intr, ReadStep::Bytes(0)));
        assert!(classify_read_error(std::io::Error::from(ErrorKind::BrokenPipe)).is_err());
        assert!(set_nonblocking(-1).is_err());
    }
}
