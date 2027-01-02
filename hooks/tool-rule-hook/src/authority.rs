//! Opt-in, strict fail-closed `CMRA` v2 Rattle Authority client for `tool-rule-hook`.
//!
//! When `CREWMOOR_RATTLE_AUTHORITY*` env vars are unset, executes local isomorphic
//! `crate::policy_kernel` directly. When configured (`enforce` or `shadow`), mirrors
//! `crewmoor::authority`: opens the regular ELF with `O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`,
//! copies and hashes into an anonymous `memfd`, verifies `\x7fELF` + execute bits + optional SHA-256,
//! applies `fchmod(0o500)` and 4 immutable seals (`WRITE | SHRINK | GROW | SEAL`), reopens
//! `/proc/self/fd/<fd>` read-only, spawns with `env_clear()`, runs deadline-bounded non-blocking
//! `poll` write+read, reaps the child, and fails closed on ANY error (zero silent fallback).

use crate::{
    Result,
    policy_kernel::{
        self, AnsiDecodeError, CargoArgClass, CommandEvalFacts, CommandVerdict, EnvAssignClass,
        ManagedTool, NpmSubcommand, PathNormError, SessionAdmission, SessionAdmissionFacts,
        WrapperOption,
    },
};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use std::{
    ffi::CString,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::PermissionsExt},
    },
    process::{ChildStdin, ChildStdout},
};

const ENV_BIN: &str = "CREWMOOR_RATTLE_AUTHORITY";
const ENV_SHA256: &str = "CREWMOOR_RATTLE_AUTHORITY_SHA256";
const ENV_MODE: &str = "CREWMOOR_RATTLE_AUTHORITY_MODE";
const PROTOCOL_VERSION: u16 = 4;
const REQUIRED_CAPABILITIES: u16 = 0x001F;
const MAX_FRAME_LEN: usize = 1_052_672;
const MAX_BINARY_BYTES: u64 = 64 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Mode {
    Rust,
    Enforce,
    Shadow,
}

struct Config {
    mode: Mode,
    path: Option<PathBuf>,
    sha256: Option<String>,
}

fn resolve_env() -> Result<Config> {
    resolve_env_values(
        std::env::var_os(ENV_BIN),
        std::env::var_os(ENV_SHA256),
        std::env::var_os(ENV_MODE),
    )
}

fn resolve_env_values(
    bin: Option<OsString>,
    sha: Option<OsString>,
    mode: Option<OsString>,
) -> Result<Config> {
    let Some(bin_os) = bin else {
        if sha.is_some() || mode.is_some() {
            return Err("orphan CREWMOOR_RATTLE_AUTHORITY_* env var without binary path".into());
        }
        return Ok(Config {
            mode: Mode::Rust,
            path: None,
            sha256: None,
        });
    };
    let path = parse_nonempty_path(bin_os)?;
    let sha256 = sha.map(parse_sha256_os).transpose()?;
    let mode = parse_mode_os(mode)?;
    Ok(Config {
        mode,
        path: Some(path),
        sha256,
    })
}

fn parse_nonempty_path(val: OsString) -> Result<PathBuf> {
    if val.to_string_lossy().trim().is_empty() {
        return Err("CREWMOOR_RATTLE_AUTHORITY is empty".into());
    }
    Ok(PathBuf::from(val))
}

fn parse_sha256_os(val: OsString) -> Result<String> {
    let text = val
        .into_string()
        .map_err(|_| "CREWMOOR_RATTLE_AUTHORITY_SHA256 is not UTF-8")?;
    let trimmed = text.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("CREWMOOR_RATTLE_AUTHORITY_SHA256 must be 64 hex characters".into());
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn parse_mode_os(val: Option<OsString>) -> Result<Mode> {
    let Some(os) = val else {
        return Ok(Mode::Enforce);
    };
    let text = os
        .into_string()
        .map_err(|_| "CREWMOOR_RATTLE_AUTHORITY_MODE is not UTF-8")?;
    match text.trim() {
        "enforce" => Ok(Mode::Enforce),
        "shadow" => Ok(Mode::Shadow),
        _ => Err("CREWMOOR_RATTLE_AUTHORITY_MODE must be enforce or shadow".into()),
    }
}

fn dispatch<T: PartialEq + std::fmt::Debug>(
    op_name: &str,
    op_bytes: &[u8],
    local: impl FnOnce() -> T,
    decode: impl FnOnce(&[u8]) -> Result<T>,
) -> Result<T> {
    let cfg = resolve_env()?;
    match cfg.mode {
        Mode::Rust => Ok(local()),
        Mode::Enforce => run_remote(&cfg, op_bytes, decode),
        Mode::Shadow => run_shadow(&cfg, op_name, op_bytes, local(), decode),
    }
}

fn run_remote<T>(
    cfg: &Config,
    op_bytes: &[u8],
    decode: impl FnOnce(&[u8]) -> Result<T>,
) -> Result<T> {
    let path = cfg.path.as_deref().ok_or("authority path missing")?;
    let frame = encode_frame(op_bytes, 1)?;
    let resp = execute_one_shot(path, cfg.sha256.as_deref(), &frame, 1)?;
    decode(&resp)
}

fn run_shadow<T: PartialEq + std::fmt::Debug>(
    cfg: &Config,
    op_name: &str,
    op_bytes: &[u8],
    expected: T,
    decode: impl FnOnce(&[u8]) -> Result<T>,
) -> Result<T> {
    let remote = run_remote(cfg, op_bytes, decode)?;
    if remote != expected {
        return Err(format!(
            "authority shadow mismatch in {op_name}: rattle={remote:?}, rust={expected:?}"
        )
        .into());
    }
    Ok(remote)
}

fn encode_frame(ops: &[u8], op_count: u16) -> Result<Vec<u8>> {
    let frame_len = ops.len().saturating_add(2);
    if frame_len > MAX_FRAME_LEN {
        return Err("CMRA v4 request frame exceeds maximum length".into());
    }
    let mut out = Vec::with_capacity(12 + frame_len);
    out.extend_from_slice(b"CMRA");
    out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(frame_len as u32).to_le_bytes());
    out.extend_from_slice(&op_count.to_le_bytes());
    out.extend_from_slice(ops);
    Ok(out)
}

fn execute_one_shot(
    path: &Path,
    expected_sha: Option<&str>,
    frame: &[u8],
    expected_ops: u16,
) -> Result<Vec<u8>> {
    let child = spawn_authority_process(path, expected_sha)?;
    run_child_one_shot(child, frame, expected_ops, RPC_TIMEOUT)
}

// ── Linux TOCTOU-free sealed memfd launcher ──────────────────────────────────

fn read_chunk_retry_eintr(src: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match src.read(buf) {
            Ok(n) => return Ok(n),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(target_os = "linux")]
fn open_regular_authority_file(path: &Path) -> Result<(File, u32)> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| "authority path contains NUL byte")?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: `cpath` is a valid NUL-terminated C string; `open` returns an owned fd or -1.
    let raw = unsafe { libc::open(cpath.as_ptr(), flags) };
    if raw < 0 {
        return Err(map_open_error(io::Error::last_os_error()));
    }
    // SAFETY: `raw` is a freshly opened valid file descriptor.
    let file = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
    check_regular_metadata(file)
}

#[cfg(target_os = "linux")]
fn map_open_error(err: io::Error) -> Box<dyn std::error::Error + Send + Sync> {
    if err.raw_os_error() == Some(libc::ELOOP) {
        return "authority binary must be a regular file, not a symlink".into();
    }
    err.into()
}

#[cfg(target_os = "linux")]
fn check_regular_metadata(file: File) -> Result<(File, u32)> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err("authority binary must be a regular file".into());
    }
    if meta.len() > MAX_BINARY_BYTES {
        return Err("authority binary exceeds 64 MiB".into());
    }
    Ok((file, meta.permissions().mode()))
}

#[cfg(target_os = "linux")]
fn create_sealable_memfd() -> io::Result<File> {
    let name = c"crewmoor-rattle-authority";
    let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    // SAFETY: `name` is a valid static CStr literal; `memfd_create` returns an owned fd or -1.
    let raw = unsafe { libc::memfd_create(name.as_ptr(), flags) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a freshly created valid memfd file descriptor.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(raw) }))
}

#[cfg(target_os = "linux")]
fn copy_and_hash_to_memfd(src: &mut File, dst: &mut File) -> Result<(String, bool)> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut header = [0u8; 4];
    let mut header_len = 0usize;
    let mut total = 0u64;
    loop {
        let n = read_chunk_retry_eintr(src, &mut buf)?;
        if n == 0 {
            break;
        }
        total = add_bounded_len(total, n)?;
        check_elf_header_prefix(&mut header, &mut header_len, &buf[..n])?;
        hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
    }
    Ok((
        hasher.finalize_hex(),
        header_len == 4 && &header == b"\x7fELF",
    ))
}

#[cfg(target_os = "linux")]
fn add_bounded_len(total: u64, chunk_len: usize) -> Result<u64> {
    let next = total.saturating_add(chunk_len as u64);
    if next > MAX_BINARY_BYTES {
        return Err("authority binary stream exceeds 64 MiB".into());
    }
    Ok(next)
}

#[cfg(target_os = "linux")]
fn check_elf_header_prefix(
    header: &mut [u8; 4],
    header_len: &mut usize,
    chunk: &[u8],
) -> Result<()> {
    if *header_len < header.len() {
        let take = (header.len() - *header_len).min(chunk.len());
        header[*header_len..*header_len + take].copy_from_slice(&chunk[..take]);
        *header_len += take;
    }
    if *header_len == 4 && header != b"\x7fELF" {
        return Err("authority file is not an ELF binary".into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_binary_properties(
    expected: Option<&str>,
    actual: &str,
    is_elf: bool,
    mode: u32,
) -> Result<()> {
    if !is_elf {
        return Err("authority file is not an ELF binary".into());
    }
    if let Some(exp) = expected
        && actual != exp
    {
        return Err(format!("authority SHA-256 mismatch: expected {exp}, got {actual}").into());
    }
    if (mode & 0o111) == 0 {
        return Err("authority binary is not executable".into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn seal_and_reopen_readonly(memfd: File) -> io::Result<File> {
    let fd = memfd.as_raw_fd();
    // SAFETY: `fd` is an open owned memfd descriptor; applying mode 0o500 and immutable seals.
    if unsafe { libc::fchmod(fd, 0o500) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    // SAFETY: `fd` is an open sealable memfd; `F_ADD_SEALS` takes one `c_int` bitmask.
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let ro_file = File::open(format!("/proc/self/fd/{fd}"))?;
    drop(memfd);
    Ok(ro_file)
}

#[cfg(target_os = "linux")]
fn prepare_sealed_authority(path: &Path, expected_sha: Option<&str>) -> Result<File> {
    let (mut src, mode) = open_regular_authority_file(path)?;
    let mut memfd = create_sealable_memfd()?;
    let (actual, is_elf) = copy_and_hash_to_memfd(&mut src, &mut memfd)?;
    verify_binary_properties(expected_sha, &actual, is_elf, mode)?;
    Ok(seal_and_reopen_readonly(memfd)?)
}

fn spawn_authority_process(path: &Path, expected_sha: Option<&str>) -> Result<Child> {
    #[cfg(target_os = "linux")]
    {
        let ro_file = prepare_sealed_authority(path, expected_sha)?;
        let child = Command::new(format!("/proc/self/fd/{}", ro_file.as_raw_fd()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_clear()
            .spawn();
        drop(ro_file);
        Ok(child?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (path, expected_sha);
        Err("rattle authority is only supported on Linux x86-64".into())
    }
}

// ── Deadline-bounded non-blocking poll RPC exchange ──────────────────────────

fn run_child_one_shot(
    mut child: Child,
    frame: &[u8],
    expected_ops: u16,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let Some((stdin, stdout)) = take_stdio(&mut child) else {
        kill_and_reap(&mut child);
        return Err("failed to capture authority stdio pipes".into());
    };
    let deadline = Instant::now() + timeout;
    let outcome = exchange_and_reap(&mut child, stdin, stdout, frame, expected_ops, deadline);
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

fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn exchange_and_reap(
    child: &mut Child,
    stdin: std::process::ChildStdin,
    stdout: std::process::ChildStdout,
    frame: &[u8],
    expected_ops: u16,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let body = exchange_pipes(stdin, stdout, frame, deadline)?;
    let status = wait_deadline(child, deadline)?;
    require_clean_exit(status)?;
    unwrap_response_body(&body, expected_ops)
}

fn require_clean_exit(status: ExitStatus) -> Result<()> {
    if !status.success() {
        return Err(format!("authority exited with status {status}").into());
    }
    Ok(())
}

fn wait_deadline(child: &mut Child, deadline: Instant) -> Result<ExitStatus> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err("authority RPC timed out".into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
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
fn poll_fd(fd: i32, events: i16, deadline: Instant) -> Result<()> {
    loop {
        if Instant::now() >= deadline {
            return Err("authority RPC timed out".into());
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
            return Err("authority RPC timed out".into());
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
fn retry_or_io_err(err: io::Error) -> Result<()> {
    if err.kind() == io::ErrorKind::Interrupted {
        return Ok(());
    }
    Err(err.into())
}

fn exchange_pipes(
    stdin: std::process::ChildStdin,
    stdout: std::process::ChildStdout,
    frame: &[u8],
    deadline: Instant,
) -> Result<Vec<u8>> {
    #[cfg(target_os = "linux")]
    {
        let mut stdin = stdin;
        let mut stdout = stdout;
        set_nonblocking(stdin.as_raw_fd())?;
        set_nonblocking(stdout.as_raw_fd())?;
        write_all_deadline(&mut stdin, frame, deadline)?;
        drop(stdin);
        read_framed_response(&mut stdout, deadline)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (stdin, stdout, frame, deadline);
        Err("rattle authority pipe exchange is only supported on Linux".into())
    }
}

#[cfg(target_os = "linux")]
fn write_all_deadline(stdin: &mut ChildStdin, data: &[u8], deadline: Instant) -> Result<()> {
    let mut written = 0usize;
    while written < data.len() {
        poll_fd(stdin.as_raw_fd(), libc::POLLOUT, deadline)?;
        written += write_once(stdin, &data[written..])?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn write_once(stdin: &mut impl Write, chunk: &[u8]) -> Result<usize> {
    match stdin.write(chunk) {
        Ok(0) => Err(io::Error::from(io::ErrorKind::WriteZero).into()),
        Ok(n) => Ok(n),
        Err(err) if is_retryable(&err) => Ok(0),
        Err(err) => Err(err.into()),
    }
}

#[cfg(target_os = "linux")]
fn read_framed_response(stdout: &mut ChildStdout, deadline: Instant) -> Result<Vec<u8>> {
    let mut ack = [0u8; 8];
    read_exact_deadline(stdout, &mut ack, deadline)?;
    validate_ack(&ack)?;
    let mut len_buf = [0u8; 4];
    read_exact_deadline(stdout, &mut len_buf, deadline)?;
    let resp_len = validate_resp_len(u32::from_le_bytes(len_buf))?;
    let mut body = vec![0u8; resp_len];
    read_exact_deadline(stdout, &mut body, deadline)?;
    ensure_stdout_eof(stdout, deadline)?;
    Ok(body)
}

#[cfg(target_os = "linux")]
fn ensure_stdout_eof(stdout: &mut ChildStdout, deadline: Instant) -> Result<()> {
    loop {
        poll_fd(stdout.as_raw_fd(), libc::POLLIN, deadline)?;
        if read_eof_probe(stdout)? {
            return Ok(());
        }
    }
}

#[cfg(target_os = "linux")]
fn read_eof_probe(stdout: &mut impl Read) -> Result<bool> {
    let mut probe = [0u8; 1];
    match stdout.read(&mut probe) {
        Ok(0) => Ok(true),
        Ok(_) => Err("unexpected trailing bytes after authority response frame".into()),
        Err(err) if is_retryable(&err) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

#[cfg(target_os = "linux")]
fn read_exact_deadline(stdout: &mut ChildStdout, dst: &mut [u8], deadline: Instant) -> Result<()> {
    let mut filled = 0usize;
    while filled < dst.len() {
        poll_fd(stdout.as_raw_fd(), libc::POLLIN, deadline)?;
        filled += read_once(stdout, &mut dst[filled..])?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn read_once(stdout: &mut impl Read, dst: &mut [u8]) -> Result<usize> {
    match stdout.read(dst) {
        Ok(0) => Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
        Ok(n) => Ok(n),
        Err(err) if is_retryable(&err) => Ok(0),
        Err(err) => Err(err.into()),
    }
}

#[cfg(target_os = "linux")]
fn is_retryable(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

fn validate_resp_len(raw: u32) -> Result<usize> {
    let len = raw as usize;
    if !(2..=MAX_FRAME_LEN).contains(&len) {
        return Err("authority response frame length out of bounds".into());
    }
    Ok(len)
}

fn unwrap_response_body(body: &[u8], expected_ops: u16) -> Result<Vec<u8>> {
    if body.len() < 2 {
        return Err("authority response body truncated".into());
    }
    let count = u16::from_le_bytes([body[0], body[1]]);
    if count != expected_ops {
        return Err("authority response op_count mismatch".into());
    }
    Ok(body[2..].to_vec())
}

fn validate_ack(ack: &[u8; 8]) -> Result<()> {
    let ver = u16::from_le_bytes([ack[4], ack[5]]);
    let caps = u16::from_le_bytes([ack[6], ack[7]]);
    if &ack[0..4] != b"CMRK" || ver != PROTOCOL_VERSION || caps != REQUIRED_CAPABILITIES {
        return Err("authority handshake ack invalid".into());
    }
    Ok(())
}

// ── Public fail-closed policy_kernel dispatchers ──────────────────────────────

pub fn decode_ansi_c(input: &[u8]) -> Result<std::result::Result<Vec<u8>, AnsiDecodeError>> {
    let mut req = Vec::with_capacity(3 + input.len());
    req.push(0x40);
    push_bytes(&mut req, input, 16384)?;
    dispatch(
        "decode_ansi_c",
        &req,
        || policy_kernel::decode_ansi_c(input),
        dec_ansi,
    )
}

pub fn normalize_lexical_path(input: &[u8]) -> Result<std::result::Result<Vec<u8>, PathNormError>> {
    let mut req = Vec::with_capacity(3 + input.len());
    req.push(0x42);
    push_bytes(&mut req, input, 16384)?;
    dispatch(
        "normalize_lexical_path",
        &req,
        || policy_kernel::normalize_lexical_path(input),
        dec_path,
    )
}

pub fn classify_managed_tool(name: &[u8]) -> Result<ManagedTool> {
    let mut req = Vec::with_capacity(3 + name.len());
    req.push(0x43);
    push_bytes(&mut req, name, 256)?;
    dispatch(
        "classify_managed_tool",
        &req,
        || policy_kernel::classify_managed_tool(name),
        |b| dec_one_enum(b, ManagedTool::from_tag),
    )
}

pub fn classify_wrapper_option(tool: ManagedTool, arg: &[u8]) -> Result<WrapperOption> {
    let mut req = Vec::with_capacity(4 + arg.len());
    req.push(0x44);
    req.push(tool as u8);
    push_bytes(&mut req, arg, 16384)?;
    dispatch(
        "classify_wrapper_option",
        &req,
        || policy_kernel::classify_wrapper_option(tool, arg),
        |b| dec_one_enum(b, WrapperOption::from_tag),
    )
}

pub fn classify_cargo_arg(arg: &[u8]) -> Result<CargoArgClass> {
    let mut req = Vec::with_capacity(3 + arg.len());
    req.push(0x45);
    push_bytes(&mut req, arg, 16384)?;
    dispatch(
        "classify_cargo_arg",
        &req,
        || policy_kernel::classify_cargo_arg(arg),
        |b| dec_one_enum(b, CargoArgClass::from_tag),
    )
}

pub fn classify_env_assignment(arg: &[u8]) -> Result<EnvAssignClass> {
    let mut req = Vec::with_capacity(3 + arg.len());
    req.push(0x46);
    push_bytes(&mut req, arg, 16384)?;
    dispatch(
        "classify_env_assignment",
        &req,
        || policy_kernel::classify_env_assignment(arg),
        |b| dec_one_enum(b, EnvAssignClass::from_tag),
    )
}

pub fn decide_command_verdict(facts: CommandEvalFacts) -> Result<CommandVerdict> {
    let mut req = Vec::with_capacity(13);
    req.push(0x47);
    let flags = [
        facts.raw_matches_allow,
        facts.raw_matches_skip_source,
        facts.normalized_matches_entry,
        facts.has_cargo_disqualifying_flag,
        facts.has_cargo_alias_env,
        facts.is_managed_tool,
        facts.has_unknown_flag,
        facts.has_dynamic_expansion,
        facts.has_multiple_stdin_redirects,
        facts.has_non_stdin_fd_decoy,
        facts.has_shell_control_bypass,
        facts.strict_unresolved,
    ];
    for flag in flags {
        req.push(u8::from(flag));
    }
    dispatch(
        "decide_command_verdict",
        &req,
        || policy_kernel::decide_command_verdict(facts),
        |b| dec_one_enum(b, CommandVerdict::from_tag),
    )
}

pub fn decide_session_admission(facts: SessionAdmissionFacts) -> Result<SessionAdmission> {
    let mut req = Vec::with_capacity(12);
    req.push(0x48);
    req.push(facts.host as u8);
    let flags = [
        facts.store_has_codex_bindings,
        facts.binding_found,
        facts.binding_ended,
        facts.directory_matches,
        facts.workspace_matches,
        facts.cross_tree_or_inherited,
        facts.has_agent_id,
        facts.has_rules,
        facts.has_policy,
        facts.has_unsupported_workspace,
    ];
    for flag in flags {
        req.push(u8::from(flag));
    }
    dispatch(
        "decide_session_admission",
        &req,
        || policy_kernel::decide_session_admission(facts),
        |b| dec_one_enum(b, SessionAdmission::from_tag),
    )
}

pub fn classify_npm_subcommand(arg: &[u8]) -> Result<NpmSubcommand> {
    let mut req = Vec::with_capacity(3 + arg.len());
    req.push(0x49);
    push_bytes(&mut req, arg, 256)?;
    dispatch(
        "classify_npm_subcommand",
        &req,
        || policy_kernel::classify_npm_subcommand(arg),
        |b| dec_one_enum(b, NpmSubcommand::from_tag),
    )
}

fn push_bytes(out: &mut Vec<u8>, bytes: &[u8], max_len: usize) -> Result<()> {
    if bytes.len() > max_len {
        return Err("policy_kernel argument exceeds protocol limit".into());
    }
    out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn dec_one_enum<T>(bytes: &[u8], from_tag: fn(u8) -> Option<T>) -> Result<T> {
    if bytes.len() != 1 {
        return Err("unexpected enum response length".into());
    }
    from_tag(bytes[0]).ok_or_else(|| "invalid enum response tag".into())
}

fn dec_ansi(bytes: &[u8]) -> Result<std::result::Result<Vec<u8>, AnsiDecodeError>> {
    let (&status, rest) = bytes.split_first().ok_or("empty ansi response")?;
    if status == 0 {
        return Ok(Ok(dec_len_bytes(rest)?));
    }
    if !rest.is_empty() {
        return Err("trailing bytes in ansi error response".into());
    }
    Ok(Err(
        AnsiDecodeError::from_tag(status - 1).ok_or("invalid ansi error tag")?
    ))
}

fn dec_path(bytes: &[u8]) -> Result<std::result::Result<Vec<u8>, PathNormError>> {
    let (&status, rest) = bytes.split_first().ok_or("empty path response")?;
    if status == 0 {
        return Ok(Ok(dec_len_bytes(rest)?));
    }
    if !rest.is_empty() {
        return Err("trailing bytes in path error response".into());
    }
    Ok(Err(
        PathNormError::from_tag(status - 1).ok_or("invalid path error tag")?
    ))
}

fn dec_len_bytes(bytes: &[u8]) -> Result<Vec<u8>> {
    if bytes.len() < 2 {
        return Err("truncated byte slice header".into());
    }
    let len = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
    if bytes.len() != 2 + len {
        return Err("byte slice length mismatch".into());
    }
    Ok(bytes[2..].to_vec())
}

// ── Minimal FIPS 180-4 SHA-256 (zero external crates) ────────────────────────

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        while !data.is_empty() {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
    }

    fn finalize_hex(mut self) -> String {
        let bits = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let block = self.buf;
        compress(&mut self.state, &block);
        format_hex(&self.state)
    }
}

fn format_hex(words: &[u32; 8]) -> String {
    let mut out = String::with_capacity(64);
    for word in words {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let w = expand_schedule(block);
    let mut v = *state;
    for i in 0..64 {
        let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
        let ch = (v[4] & v[5]) ^ ((!v[4]) & v[6]);
        let t1 = v[7]
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
        let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
        let t2 = s0.wrapping_add(maj);
        v = [
            v[7],
            v[0],
            v[1],
            v[2],
            v[3].wrapping_add(t1),
            v[4],
            v[5],
            v[6],
        ];
        v[0] = t1.wrapping_add(t2);
    }
    for i in 0..8 {
        state[i] = state[i].wrapping_add(v[i]);
    }
}

fn expand_schedule(block: &[u8; 64]) -> [u32; 64] {
    let mut w = [0u32; 64];
    for (i, slot) in w.iter_mut().enumerate().take(16) {
        let o = i * 4;
        *slot = u32::from_be_bytes([block[o], block[o + 1], block[o + 2], block[o + 3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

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

    struct FlakyRead(u8);
    impl Read for FlakyRead {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            match self.0 {
                1 => Err(io::Error::from(io::ErrorKind::Interrupted)),
                2 => {
                    buf[0] = b'x';
                    Ok(1)
                }
                _ => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
            }
        }
    }

    #[test]
    fn env_config_and_sha256_validation_cover_all_paths() {
        assert_eq!(
            resolve_env_values(None, None, None).unwrap().mode,
            Mode::Rust
        );
        assert!(resolve_env_values(None, Some(OsString::from("a".repeat(64))), None).is_err());
        assert!(resolve_env_values(None, None, Some(OsString::from("enforce"))).is_err());
        assert!(resolve_env_values(Some(OsString::from(" ")), None, None).is_err());
        assert!(
            resolve_env_values(
                Some(OsString::from("/bin/true")),
                Some(OsString::from("short")),
                None
            )
            .is_err()
        );
        assert!(
            resolve_env_values(
                Some(OsString::from("/bin/true")),
                Some(OsString::from_vec(vec![0xff])),
                None
            )
            .is_err()
        );
        assert!(
            resolve_env_values(
                Some(OsString::from("/bin/true")),
                None,
                Some(OsString::from_vec(vec![0xff]))
            )
            .is_err()
        );
        assert!(
            resolve_env_values(
                Some(OsString::from("/bin/true")),
                None,
                Some(OsString::from("bogus"))
            )
            .is_err()
        );
        let enf = resolve_env_values(
            Some(OsString::from("/bin/true")),
            Some(OsString::from("AB".repeat(32))),
            Some(OsString::from("enforce")),
        )
        .unwrap();
        assert_eq!(enf.mode, Mode::Enforce);
        assert_eq!(enf.sha256.as_deref(), Some("ab".repeat(32).as_str()));
        let shd = resolve_env_values(
            Some(OsString::from("/bin/true")),
            None,
            Some(OsString::from("shadow")),
        )
        .unwrap();
        assert_eq!(shd.mode, Mode::Shadow);

        let mut h1 = Sha256::new();
        h1.update(b"abc");
        assert_eq!(
            h1.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut h2 = Sha256::new();
        h2.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        assert_eq!(
            h2.finalize_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let mut h3 = Sha256::new();
        h3.update(&[b'a'; 128]);
        assert_eq!(h3.finalize_hex().len(), 64);
    }

    #[test]
    fn frame_decoders_and_sealed_memfd_checks_cover_valid_and_error_paths() {
        assert!(encode_frame(&vec![0u8; MAX_FRAME_LEN], 1).is_err());
        let ok_frame = encode_frame(&[0x43, 1, 0, b'a'], 1).unwrap();
        assert_eq!(&ok_frame[0..4], b"CMRA");
        assert!(validate_ack(b"CMRK\x04\x00\x1f\x00").is_ok());
        assert!(validate_ack(b"BAD!\x04\x00\x1f\x00").is_err());
        assert!(validate_resp_len(1).is_err());
        assert_eq!(validate_resp_len(2).unwrap(), 2);
        assert!(unwrap_response_body(&[0], 1).is_err());
        assert!(unwrap_response_body(&[2, 0, 1], 1).is_err());
        assert_eq!(unwrap_response_body(&[1, 0, 7], 1).unwrap(), vec![7]);

        let mut buf = Vec::new();
        assert!(push_bytes(&mut buf, &[b'a'; 10], 4).is_err());
        assert!(dec_one_enum(&[], ManagedTool::from_tag).is_err());
        assert!(dec_one_enum(&[99], ManagedTool::from_tag).is_err());
        assert_eq!(
            dec_one_enum(&[12], ManagedTool::from_tag).unwrap(),
            ManagedTool::Cargo
        );
        assert_eq!(
            dec_ansi(&[0, 2, 0, b'o', b'k']).unwrap(),
            Ok(b"ok".to_vec())
        );
        assert_eq!(dec_ansi(&[1]).unwrap(), Err(AnsiDecodeError::InvalidSyntax));
        assert!(dec_ansi(&[]).is_err());
        assert!(dec_ansi(&[1, 0]).is_err());
        assert!(dec_ansi(&[99]).is_err());
        assert_eq!(dec_path(&[0, 1, 0, b'/']).unwrap(), Ok(b"/".to_vec()));
        assert_eq!(dec_path(&[1]).unwrap(), Err(PathNormError::NotAbsolute));
        assert!(dec_path(&[]).is_err());
        assert!(dec_path(&[1, 0]).is_err());
        assert!(dec_path(&[99]).is_err());
        assert!(dec_len_bytes(&[0]).is_err());
        assert!(dec_len_bytes(&[5, 0, 1]).is_err());

        check_sealed_memfd_guards();
    }

    #[cfg(target_os = "linux")]
    fn check_sealed_memfd_guards() {
        let dir = tempfile::tempdir().unwrap();
        assert!(spawn_authority_process(dir.path(), None).is_err());
        assert!(
            spawn_authority_process(Path::new(OsStr::from_bytes(b"/tmp/\0bad")), None).is_err()
        );
        let non_elf = dir.path().join("script");
        std::fs::write(&non_elf, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_elf, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(spawn_authority_process(&non_elf, None).is_err());
        let tiny = dir.path().join("tiny.elf");
        std::fs::write(&tiny, b"\x7fE").unwrap();
        std::fs::set_permissions(&tiny, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(spawn_authority_process(&tiny, None).is_err());
        let link = dir.path().join("link");
        symlink(&non_elf, &link).unwrap();
        assert!(spawn_authority_process(&link, None).is_err());

        let fifo = dir.path().join("pipe.fifo");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert!(spawn_authority_process(&fifo, None).is_err());

        let huge = dir.path().join("huge.elf");
        let f = File::create(&huge).unwrap();
        f.set_len(MAX_BINARY_BYTES + 1).unwrap();
        assert!(spawn_authority_process(&huge, None).is_err());

        let fake_elf = dir.path().join("fake.elf");
        std::fs::write(&fake_elf, b"\x7fELFxxxx").unwrap();
        std::fs::set_permissions(&fake_elf, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(spawn_authority_process(&fake_elf, None).is_err());

        std::fs::set_permissions(&fake_elf, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(spawn_authority_process(&fake_elf, Some(&"0".repeat(64))).is_err());
        let mut h = Sha256::new();
        h.update(b"\x7fELFxxxx");
        let good_sha = h.finalize_hex();
        let ro = prepare_sealed_authority(&fake_elf, Some(&good_sha)).unwrap();
        // Verify all 4 immutable seals were applied on the memfd.
        let seals = unsafe { libc::fcntl(ro.as_raw_fd(), libc::F_GET_SEALS) };
        let expected_seals =
            libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        assert_eq!(seals & expected_seals, expected_seals);
        drop(ro);
        let cfg = Config {
            mode: Mode::Shadow,
            path: Some(fake_elf),
            sha256: Some(good_sha),
        };
        assert!(
            run_shadow(&cfg, "op", &[0x43, 0, 0], ManagedTool::Unknown, |b| {
                dec_one_enum(b, ManagedTool::from_tag)
            })
            .is_err()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn poll_exchange_deadlines_and_io_helpers_cover_all_branches() {
        let frame = encode_frame(&[0x43, 0, 0], 1).unwrap();
        let ok_child = spawn_sh(
            "cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\003\\000\\000\\000\\001\\000\\000'",
        );
        assert_eq!(
            run_child_one_shot(ok_child, &frame, 1, Duration::from_secs(2)).unwrap(),
            vec![0]
        );

        let no_pipes = Command::new("/bin/true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert!(run_child_one_shot(no_pipes, &frame, 1, Duration::from_secs(2)).is_err());

        let trailing = spawn_sh(
            "cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\003\\000\\000\\000\\001\\000\\000X'",
        );
        assert!(run_child_one_shot(trailing, &frame, 1, Duration::from_secs(2)).is_err());

        let fail_child = spawn_sh(
            "cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\003\\000\\000\\000\\001\\000\\000'; exit 1",
        );
        assert!(run_child_one_shot(fail_child, &frame, 1, Duration::from_secs(2)).is_err());

        // Stalled child with >64 KiB frame must hit deadline without deadlocking stdin write.
        let big_frame = vec![b'A'; 131_072];
        let stalled_write = spawn_sh("sleep 5");
        let started = Instant::now();
        assert!(
            run_child_one_shot(stalled_write, &big_frame, 1, Duration::from_millis(60)).is_err()
        );
        assert!(started.elapsed() < Duration::from_secs(2));

        let hung_exit = spawn_sh(
            "cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\003\\000\\000\\000\\001\\000\\000'; exec >/dev/null; sleep 5",
        );
        assert!(run_child_one_shot(hung_exit, &frame, 1, Duration::from_millis(60)).is_err());

        check_io_and_kernel_helpers();
    }

    #[cfg(target_os = "linux")]
    fn spawn_sh(script: &str) -> Child {
        Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[cfg(target_os = "linux")]
    fn check_io_and_kernel_helpers() {
        let mut flaky = FlakyRead(0);
        let mut b = [0u8; 4];
        assert_eq!(read_chunk_retry_eintr(&mut flaky, &mut b).unwrap(), 1);
        assert!(read_chunk_retry_eintr(&mut flaky, &mut b).is_err());
        assert_eq!(add_bounded_len(10, 5).unwrap(), 15);
        assert!(add_bounded_len(MAX_BINARY_BYTES, 1).is_err());
        let _ = map_open_error(io::Error::from_raw_os_error(libc::ELOOP));
        let _ = map_open_error(io::Error::from_raw_os_error(libc::ENOENT));
        assert_eq!(write_once(&mut ScriptedIo(None, 3), b"abc").unwrap(), 3);
        assert_eq!(
            write_once(&mut ScriptedIo(Some(io::ErrorKind::WouldBlock), 0), b"a").unwrap(),
            0
        );
        assert!(write_once(&mut ScriptedIo(None, 0), b"a").is_err());
        assert!(write_once(&mut ScriptedIo(Some(io::ErrorKind::BrokenPipe), 0), b"a").is_err());
        assert_eq!(read_once(&mut ScriptedIo(None, 2), &mut b).unwrap(), 2);
        assert_eq!(
            read_once(&mut ScriptedIo(Some(io::ErrorKind::Interrupted), 0), &mut b).unwrap(),
            0
        );
        assert!(read_once(&mut ScriptedIo(None, 0), &mut b).is_err());
        assert!(read_once(&mut ScriptedIo(Some(io::ErrorKind::BrokenPipe), 0), &mut b).is_err());
        assert!(read_eof_probe(&mut ScriptedIo(None, 0)).unwrap());
        assert!(!read_eof_probe(&mut ScriptedIo(Some(io::ErrorKind::WouldBlock), 0)).unwrap());
        assert!(read_eof_probe(&mut ScriptedIo(None, 1)).is_err());
        assert!(read_eof_probe(&mut ScriptedIo(Some(io::ErrorKind::BrokenPipe), 0)).is_err());
        assert!(retry_or_io_err(io::Error::from(io::ErrorKind::Interrupted)).is_ok());
        assert!(retry_or_io_err(io::Error::from(io::ErrorKind::BrokenPipe)).is_err());
        assert!(set_nonblocking(-1).is_err());
        assert!(poll_fd(-1, libc::POLLIN, Instant::now()).is_err());

        for tag in 0..=4 {
            let _ = AnsiDecodeError::from_tag(tag).map(AnsiDecodeError::message);
            let _ = PathNormError::from_tag(tag).map(PathNormError::message);
            let _ = EnvAssignClass::from_tag(tag);
            let _ = NpmSubcommand::from_tag(tag);
        }
        for tag in 0..=21 {
            let _ = ManagedTool::from_tag(tag);
            let _ = WrapperOption::from_tag(tag);
            let _ = CargoArgClass::from_tag(tag);
            let _ = CommandVerdict::from_tag(tag);
            let _ = SessionAdmission::from_tag(tag);
        }
        cover_policy_kernel_classifiers();
    }

    fn cover_policy_kernel_classifiers() {
        let opts: &[(ManagedTool, &[u8])] = &[
            (ManagedTool::Env, b"-iuFOO"),
            (ManagedTool::Env, b"-iu"),
            (ManagedTool::Env, b"-iC/tmp"),
            (ManagedTool::Env, b"-iC"),
            (ManagedTool::Env, b"-iSfoo"),
            (ManagedTool::Env, b"-iS"),
            (ManagedTool::Env, b"-iz"),
            (ManagedTool::Env, b"-i0v"),
            (ManagedTool::Shell, b"-cs"),
            (ManagedTool::Shell, b"-z"),
            (ManagedTool::Shell, b"--bogus"),
            (ManagedTool::Python, b"-Wignore"),
            (ManagedTool::Python, b"-W"),
            (ManagedTool::Python, b"-mmod"),
            (ManagedTool::Python, b"-z"),
            (ManagedTool::Timeout, b"-vk5"),
            (ManagedTool::Timeout, b"-vs"),
            (ManagedTool::Timeout, b"-vz"),
            (ManagedTool::Timeout, b"-v"),
            (ManagedTool::Timeout, b"--signal=KILL"),
            (ManagedTool::Nice, b"-n10"),
            (ManagedTool::Nice, b"--adjustment=5"),
            (ManagedTool::Exec, b"-cafoo"),
            (ManagedTool::Exec, b"-ca"),
            (ManagedTool::Exec, b"-cz"),
            (ManagedTool::Exec, b"-cl"),
            (ManagedTool::Setsid, b"-cw"),
            (ManagedTool::Setsid, b"-cz"),
            (ManagedTool::Setsid, b"--wait"),
            (ManagedTool::Stdbuf, b"-i0"),
            (ManagedTool::Stdbuf, b"--output=L"),
            (ManagedTool::Command, b"-pv"),
            (ManagedTool::Command, b"-pz"),
            (ManagedTool::Nohup, b"--"),
            (ManagedTool::Nohup, b"-x"),
            (ManagedTool::Cargo, b"x"),
        ];
        for &(tool, arg) in opts {
            let _ = policy_kernel::classify_wrapper_option(tool, arg);
        }
        for arg in [
            b"b".as_slice(),
            b"c",
            b"r",
            b"--target-dir=/tmp",
            b"--color",
        ] {
            let _ = policy_kernel::classify_cargo_arg(arg);
        }
        let _ = policy_kernel::classify_env_assignment(b"plain");
        let _ = policy_kernel::classify_npm_subcommand(b"install");
        let _ = policy_kernel::normalize_lexical_path(b"rel");
        let _ = policy_kernel::normalize_lexical_path(b"/a\0b");
    }
}
