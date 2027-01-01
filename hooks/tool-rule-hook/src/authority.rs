//! Opt-in, strict fail-closed `CMRA` v2 Rattle Authority client for `tool-rule-hook`.
//!
//! When `CREWMOOR_RATTLE_AUTHORITY*` env vars are unset, executes local isomorphic
//! `crate::policy_kernel` directly. When configured (`enforce` or `shadow`), verifies
//! regular ELF file (`O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`), optional SHA-256 pin,
//! spawns `/proc/self/fd/<fd>` with `env_clear()`, exchanges one `CMRA` v2 framed RPC,
//! reaps the child, and fails closed on ANY error (zero silent fallback).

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
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::fd::AsRawFd,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const ENV_BIN: &str = "CREWMOOR_RATTLE_AUTHORITY";
const ENV_SHA256: &str = "CREWMOOR_RATTLE_AUTHORITY_SHA256";
const ENV_MODE: &str = "CREWMOOR_RATTLE_AUTHORITY_MODE";
const PROTOCOL_VERSION: u16 = 2;
const REQUIRED_CAPABILITIES: u16 = 0x0007;
const MAX_FRAME_LEN: usize = 65536;
const MAX_BINARY_BYTES: u64 = 64 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(4);
const O_NOFOLLOW_NONBLOCK: i32 = 0x20000 | 0x800;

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
        return Err("CMRA v2 request frame exceeds 65536 bytes".into());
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
    let file = open_verified_elf(path, expected_sha)?;
    let mut child = spawn_verified_fd(&file)?;
    drop(file);
    let deadline = Instant::now() + RPC_TIMEOUT;
    let outcome = exchange_and_wait(&mut child, frame, expected_ops, deadline);
    if outcome.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    outcome
}

fn open_verified_elf(path: &Path, expected_sha: Option<&str>) -> Result<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_BINARY_BYTES || (meta.permissions().mode() & 0o111) == 0
    {
        return Err("authority binary must be a regular executable ELF <= 64 MiB".into());
    }
    verify_elf_and_hash(&mut file, expected_sha)?;
    Ok(file)
}

fn verify_elf_and_hash(file: &mut File, expected_sha: Option<&str>) -> Result<()> {
    let mut buf = [0u8; 8192];
    let mut hdr = [0u8; 4];
    let mut hdr_len = 0usize;
    let mut total = 0u64;
    let mut hasher = Sha256::new();
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_BINARY_BYTES {
            return Err("authority binary exceeds 64 MiB".into());
        }
        collect_header(&mut hdr, &mut hdr_len, &buf[..n]);
        if expected_sha.is_some() {
            hasher.update(&buf[..n]);
        }
    }
    check_header_and_digest(&hdr, hdr_len, expected_sha, hasher)
}

fn collect_header(hdr: &mut [u8; 4], hdr_len: &mut usize, chunk: &[u8]) {
    if *hdr_len < 4 {
        let take = (4 - *hdr_len).min(chunk.len());
        hdr[*hdr_len..*hdr_len + take].copy_from_slice(&chunk[..take]);
        *hdr_len += take;
    }
}

fn check_header_and_digest(
    hdr: &[u8; 4],
    hdr_len: usize,
    expected_sha: Option<&str>,
    hasher: Sha256,
) -> Result<()> {
    if hdr_len < 4 || hdr != b"\x7fELF" {
        return Err("authority file is not an ELF binary".into());
    }
    if let Some(exp) = expected_sha {
        let actual = hasher.finalize_hex();
        if actual != exp {
            return Err(format!("authority SHA-256 mismatch: expected {exp}, got {actual}").into());
        }
    }
    Ok(())
}

fn spawn_verified_fd(file: &File) -> Result<Child> {
    let fd_path = format!("/proc/self/fd/{}", file.as_raw_fd());
    Ok(Command::new(fd_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .spawn()?)
}

fn exchange_and_wait(
    child: &mut Child,
    frame: &[u8],
    expected_ops: u16,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let mut stdin = child.stdin.take().ok_or("authority stdin missing")?;
    let stdout = child.stdout.take().ok_or("authority stdout missing")?;
    let out_rx = spawn_reader(stdout);
    let _ = stdin.write_all(frame);
    drop(stdin);
    let status = wait_deadline(child, deadline)?;
    let raw = recv_deadline(&out_rx, deadline)?;
    if !status.success() {
        return Err(format!("authority exited with status {status}").into());
    }
    unwrap_response(&raw, expected_ops)
}

fn spawn_reader(
    mut stdout: std::process::ChildStdout,
) -> mpsc::Receiver<std::result::Result<Vec<u8>, String>> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = (&mut stdout)
            .take((MAX_FRAME_LEN + 13) as u64)
            .read_to_end(&mut buf)
            .map(|_| buf)
            .map_err(|e| e.to_string());
        let _ = tx.send(res);
    });
    rx
}

fn wait_deadline(child: &mut Child, deadline: Instant) -> Result<std::process::ExitStatus> {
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

fn recv_deadline(
    rx: &mpsc::Receiver<std::result::Result<Vec<u8>, String>>,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let rem = deadline.saturating_duration_since(Instant::now());
    let res = rx
        .recv_timeout(rem)
        .map_err(|_| "authority stdout timed out")?;
    res.map_err(Into::into)
}

fn unwrap_response(raw: &[u8], expected_ops: u16) -> Result<Vec<u8>> {
    if raw.len() < 14 {
        return Err("authority response frame truncated".into());
    }
    validate_ack(raw)?;
    let frame_len = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
    if frame_len < 2 || raw.len() != 12 + frame_len {
        return Err("authority response frame length mismatch".into());
    }
    let count = u16::from_le_bytes([raw[12], raw[13]]);
    if count != expected_ops {
        return Err("authority response op_count mismatch".into());
    }
    Ok(raw[14..].to_vec())
}

fn validate_ack(raw: &[u8]) -> Result<()> {
    let ver = u16::from_le_bytes([raw[4], raw[5]]);
    let caps = u16::from_le_bytes([raw[6], raw[7]]);
    if &raw[0..4] != b"CMRK" || ver != PROTOCOL_VERSION || caps != REQUIRED_CAPABILITIES {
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
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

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
    fn frame_decoders_and_elf_checks_cover_valid_and_error_paths() {
        assert!(encode_frame(&vec![0u8; MAX_FRAME_LEN], 1).is_err());
        let ok_frame = encode_frame(&[0x43, 1, 0, b'a'], 1).unwrap();
        assert_eq!(&ok_frame[0..4], b"CMRA");
        assert!(unwrap_response(b"short", 1).is_err());
        assert!(unwrap_response(b"BAD!\x02\x00\x07\x00\x03\x00\x00\x00\x01\x00\x01", 1).is_err());
        assert!(unwrap_response(b"CMRK\x02\x00\x07\x00\x01\x00\x00\x00\x01\x00", 1).is_err());
        assert!(unwrap_response(b"CMRK\x02\x00\x07\x00\x03\x00\x00\x00\x02\x00\x01", 1).is_err());
        assert_eq!(
            unwrap_response(b"CMRK\x02\x00\x07\x00\x03\x00\x00\x00\x01\x00\x07", 1).unwrap(),
            vec![7]
        );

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

        let dir = tempfile::tempdir().unwrap();
        assert!(open_verified_elf(dir.path(), None).is_err());
        let non_elf = dir.path().join("script");
        std::fs::write(&non_elf, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_elf, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(open_verified_elf(&non_elf, None).is_err());
        let link = dir.path().join("link");
        symlink(&non_elf, &link).unwrap();
        assert!(open_verified_elf(&link, None).is_err());
        let fake_elf = dir.path().join("fake.elf");
        std::fs::write(&fake_elf, b"\x7fELFxxxx").unwrap();
        std::fs::set_permissions(&fake_elf, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(open_verified_elf(&fake_elf, Some(&"0".repeat(64))).is_err());
        let mut h = Sha256::new();
        h.update(b"\x7fELFxxxx");
        let good_sha = h.finalize_hex();
        let file = open_verified_elf(&fake_elf, Some(&good_sha)).unwrap();
        assert!(spawn_verified_fd(&file).is_err());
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

    #[test]
    fn exchange_and_wait_and_policy_kernel_tags_cover_remaining_branches() {
        let frame = encode_frame(&[0x43, 0, 0], 1).unwrap();
        let mut ok_child = Command::new("/bin/sh")
            .args([
                "-c",
                "cat >/dev/null; printf 'CMRK\\002\\000\\007\\000\\003\\000\\000\\000\\001\\000\\000'",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let resp = exchange_and_wait(
            &mut ok_child,
            &frame,
            1,
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(resp, vec![0]);

        let mut fail_child = Command::new("/bin/sh")
            .args(["-c", "cat >/dev/null; exit 1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        assert!(
            exchange_and_wait(
                &mut fail_child,
                &frame,
                1,
                Instant::now() + Duration::from_secs(2)
            )
            .is_err()
        );

        let mut hung = Command::new("/bin/sleep")
            .arg("5")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        assert!(
            exchange_and_wait(
                &mut hung,
                &frame,
                1,
                Instant::now() + Duration::from_millis(25)
            )
            .is_err()
        );
        let _ = hung.kill();
        let _ = hung.wait();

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
