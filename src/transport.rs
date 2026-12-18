use crate::{Result, failure::NativeFailure};
use std::{
    io::Seek,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

/// Failure before the child CLI process was spawned; nothing could have been submitted.
#[derive(Debug)]
pub struct SpawnError(Box<dyn std::error::Error>);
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
type PipeReader = std::thread::JoinHandle<std::result::Result<Vec<u8>, String>>;

/// Capture child stdout/stderr via OS pipes with zero temporary files or `TMPDIR` dependency.
pub(crate) fn output_piped(cmd: &mut Command, limit: Duration) -> Result<Output> {
    let (mut child, out_reader, err_reader) = spawn_piped(cmd).map_err(SpawnError)?;
    let status = wait(&mut child, limit)?;
    let stdout = join_pipe(out_reader)?;
    let stderr = join_pipe(err_reader)?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}
fn spawn_piped(cmd: &mut Command) -> Result<(Child, PipeReader, PipeReader)> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or("native CLI stdout pipe missing")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("native CLI stderr pipe missing")?;
    Ok((child, read_pipe(stdout), read_pipe(stderr)))
}
fn read_pipe<R: std::io::Read + Send + 'static>(mut reader: R) -> PipeReader {
    std::thread::spawn(move || {
        const LIMIT: u64 = 8 * 1024 * 1024;
        crate::fs_util::read_bounded(&mut reader, LIMIT, "native CLI output")
            .map_err(|error| error.to_string())
    })
}
fn join_pipe(handle: PipeReader) -> Result<Vec<u8>> {
    let result = handle
        .join()
        .map_err(|_| "native CLI pipe reader panicked")?;
    result.map_err(Into::into)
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
fn wait(child: &mut Child, limit: Duration) -> Result<std::process::ExitStatus> {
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
fn timeout(child: &mut Child) -> Result<std::process::ExitStatus> {
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(NativeFailure {
        code: "timeout".into(),
        message: format!(
            "owned CLI {} timed out; request outcome unknown; never resend",
            child.id()
        ),
    }
    .into())
}
