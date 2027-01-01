//! Cross-component trust anchor & protocol version handshake (`crewmoor trust-check`, Issue #145).
//!
//! Verifies `crewmoor` itself, `tool-rule-hook` (`O_NOFOLLOW`, `O_NONBLOCK`, mode `0o111`,
//! fd-inode, SHA-256, and `/proc/self/fd/<fd>` `--version` probe), and optional
//! `crewmoor-rattle-authority` (`O_NOFOLLOW`, mode `0o111`, SHA-256, and live `CMRA` handshake)
//! so binary/plugin drift after upgrades is surfaced explicitly.

use crate::{
    Result,
    authority::{
        ENV_AUTHORITY_BIN, ENV_AUTHORITY_SHA256, PROTOCOL_VERSION, REQUIRED_CAPABILITIES,
        client::RattleAuthorityClient, codec,
    },
    fs_util::open_regular_nofollow_capped,
    message::verify_handoff::hash_open_file_capped,
};
use serde::Serialize;
use std::{
    env,
    fs::File,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const USAGE: &str = "usage: crewmoor trust-check [--json|--compact] [--checker PATH] [--expected-checker-sha256 HEX] [--authority PATH] [--expected-authority-sha256 HEX]";
const CHECKER_ENV: &str = "TOOL_RULE_HOOK_EXECUTABLE";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;

/// Options for [`run_trust_check`].
#[derive(Clone, Debug, Default)]
pub struct TrustCheckOptions {
    pub checker: Option<PathBuf>,
    pub expected_checker_sha256: Option<String>,
    pub authority: Option<PathBuf>,
    pub expected_authority_sha256: Option<String>,
}

/// Verification receipt for one component in the trust handshake.
#[derive(Clone, Debug, Serialize)]
pub struct ComponentTrust {
    pub component: &'static str,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inode: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Aggregate cross-component trust report emitted by `crewmoor trust-check`.
#[derive(Clone, Debug, Serialize)]
pub struct TrustReport {
    pub overall: &'static str,
    pub drift_detected: bool,
    pub crewmoor_version: &'static str,
    pub cmra_protocol_version: u16,
    pub cmra_required_capabilities: u16,
    pub components: Vec<ComponentTrust>,
}

/// CLI entrypoint for `crewmoor trust-check`.
pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    let (compact, opts) = parse_args(args)?;
    let report = run_trust_check(&opts);
    if compact {
        println!("{}", format_trust_compact(&report));
    } else {
        let encoded = serde_json::to_string_pretty(&report)?;
        println!("{encoded}");
    }
    if report.drift_detected {
        return Err(format!("trust-check detected drift (overall={})", report.overall).into());
    }
    Ok(())
}

/// Executes deterministic cross-component trust & protocol handshake checks.
pub fn run_trust_check(opts: &TrustCheckOptions) -> TrustReport {
    let checker_path = opts.checker.clone().or_else(|| env_path(CHECKER_ENV));
    let auth_path = opts
        .authority
        .clone()
        .or_else(|| env_path(ENV_AUTHORITY_BIN));
    let auth_sha = opts.expected_authority_sha256.clone().or_else(|| {
        env::var(ENV_AUTHORITY_SHA256)
            .ok()
            .filter(|s| !s.trim().is_empty())
    });

    let components = vec![
        check_crewmoor_self(),
        check_checker(
            checker_path.as_deref(),
            opts.expected_checker_sha256.as_deref(),
        ),
        check_authority(auth_path.as_deref(), auth_sha.as_deref()),
    ];
    let drift_detected = components.iter().any(|c| c.status == "drift");
    let overall = if drift_detected { "drift" } else { "trusted" };
    TrustReport {
        overall,
        drift_detected,
        crewmoor_version: env!("CARGO_PKG_VERSION"),
        cmra_protocol_version: PROTOCOL_VERSION,
        cmra_required_capabilities: REQUIRED_CAPABILITIES,
        components,
    }
}

/// Formats a concise human-readable trust summary for `--compact`.
pub fn format_trust_compact(report: &TrustReport) -> String {
    let mut lines = vec![format!(
        "信任锚握手：{} · crewmoor {} · CMRA v{} (caps=0x{:04x})",
        report.overall,
        report.crewmoor_version,
        report.cmra_protocol_version,
        report.cmra_required_capabilities,
    )];
    for c in &report.components {
        let sha = c.sha256.as_deref().and_then(|s| s.get(..12)).unwrap_or("-");
        let ver = c.version.as_deref().unwrap_or("-");
        let det = c.detail.as_deref().unwrap_or("ok");
        lines.push(format!(
            "  [{}] {}: ver={ver} sha={sha} ({det})",
            c.status, c.component
        ));
    }
    lines.join("\n")
}

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn check_crewmoor_self() -> ComponentTrust {
    let Ok(exe) = env::current_exe().and_then(|p| p.canonicalize()) else {
        return drift_component("crewmoor", None, "cannot resolve current executable");
    };
    match inspect_regular_binary(&exe) {
        Ok((_file, sha, dev, ino)) => ComponentTrust {
            component: "crewmoor",
            status: "trusted",
            path: Some(exe.display().to_string()),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            sha256: Some(sha),
            device: Some(dev),
            inode: Some(ino),
            detail: None,
        },
        Err(detail) => drift_component("crewmoor", Some(&exe), &detail),
    }
}

fn check_checker(path: Option<&Path>, expected_sha: Option<&str>) -> ComponentTrust {
    let Some(path) = path else {
        return not_configured("tool-rule-hook");
    };
    let (file, sha, dev, ino) = match inspect_regular_binary(path) {
        Ok(vals) => vals,
        Err(detail) => return drift_component("tool-rule-hook", Some(path), &detail),
    };
    if let Some(err) = check_expected_sha(expected_sha, &sha) {
        return drift_component("tool-rule-hook", Some(path), &err);
    }
    match probe_binary_version(&file) {
        Ok(ver) => ComponentTrust {
            component: "tool-rule-hook",
            status: "trusted",
            path: Some(path.display().to_string()),
            version: Some(ver),
            sha256: Some(sha),
            device: Some(dev),
            inode: Some(ino),
            detail: None,
        },
        Err(detail) => drift_component("tool-rule-hook", Some(path), &detail),
    }
}

fn check_authority(path: Option<&Path>, expected_sha: Option<&str>) -> ComponentTrust {
    let Some(path) = path else {
        return not_configured("crewmoor-rattle-authority");
    };
    let (_file, sha, dev, ino) = match inspect_regular_binary(path) {
        Ok(vals) => vals,
        Err(detail) => return drift_component("crewmoor-rattle-authority", Some(path), &detail),
    };
    if let Some(err) = check_expected_sha(expected_sha, &sha) {
        return drift_component("crewmoor-rattle-authority", Some(path), &err);
    }
    let client =
        RattleAuthorityClient::with_timeout(path.to_path_buf(), Some(sha.clone()), PROBE_TIMEOUT);
    let mut req = Vec::with_capacity(1);
    codec::enc_timeline_init(&mut req);
    match client.call_single(&req, codec::dec_timeline_state) {
        Ok(_) => ComponentTrust {
            component: "crewmoor-rattle-authority",
            status: "trusted",
            path: Some(path.display().to_string()),
            version: Some(format!("CMRA/v{PROTOCOL_VERSION}")),
            sha256: Some(sha),
            device: Some(dev),
            inode: Some(ino),
            detail: None,
        },
        Err(err) => drift_component("crewmoor-rattle-authority", Some(path), &err.to_string()),
    }
}

fn inspect_regular_binary(path: &Path) -> std::result::Result<(File, String, u64, u64), String> {
    let mut file = open_regular_nofollow_capped(path, MAX_BINARY_BYTES)?;
    let meta = file.metadata().map_err(|e| format!("stat failed: {e}"))?;
    if (meta.mode() & 0o111) == 0 {
        return Err("binary is not executable (mode lacks 0o111)".into());
    }
    let sha = hash_open_file_capped(&mut file, MAX_BINARY_BYTES)?;
    Ok((file, sha, meta.dev(), meta.ino()))
}

fn check_expected_sha(expected: Option<&str>, actual: &str) -> Option<String> {
    let exp_raw = expected?;
    let Ok(exp) = codec::normalize_sha256(exp_raw) else {
        return Some("expected SHA-256 must be 64 hex characters".into());
    };
    if exp != actual {
        return Some(format!("SHA-256 drift: expected {exp}, actual {actual}"));
    }
    None
}

fn probe_binary_version(file: &File) -> std::result::Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        let mut cmd = fd_version_command(file);
        let out = crate::transport::output_piped(&mut cmd, PROBE_TIMEOUT)
            .map_err(|e| format!("version probe failed: {e}"))?;
        if !out.status.success() {
            return Err(format!("version probe exited with {}", out.status));
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if text.is_empty() {
            return Err("version probe produced empty output".into());
        }
        Ok(text)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = file;
        Err("fd-bound version probe requires Linux /proc/self/fd".into())
    }
}

#[cfg(target_os = "linux")]
fn fd_version_command(file: &File) -> Command {
    use std::os::unix::{io::AsRawFd, process::CommandExt};
    let raw_fd = file.as_raw_fd();
    let mut cmd = Command::new(format!("/proc/self/fd/{raw_fd}"));
    cmd.arg("--version").stdin(Stdio::null()).env_clear();
    // SAFETY: pre_exec runs in the forked child before execve; fcntl(F_SETFD, 0) is
    // async-signal-safe and clears CLOEXEC only on this verified fd so both ELF binaries
    // and shebang scripts execute directly from the verified open inode without TOCTOU.
    unsafe {
        cmd.pre_exec(move || clear_cloexec(raw_fd));
    }
    cmd
}

#[cfg(target_os = "linux")]
fn clear_cloexec(fd: std::os::unix::io::RawFd) -> std::io::Result<()> {
    // SAFETY: fcntl(F_SETFD, 0) is async-signal-safe and operates on the child's verified fd.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
    (rc >= 0)
        .then_some(())
        .ok_or_else(std::io::Error::last_os_error)
}

fn not_configured(component: &'static str) -> ComponentTrust {
    ComponentTrust {
        component,
        status: "not_configured",
        path: None,
        version: None,
        sha256: None,
        device: None,
        inode: None,
        detail: Some("not configured".into()),
    }
}

fn drift_component(component: &'static str, path: Option<&Path>, detail: &str) -> ComponentTrust {
    ComponentTrust {
        component,
        status: "drift",
        path: path.map(|p| p.display().to_string()),
        version: None,
        sha256: None,
        device: None,
        inode: None,
        detail: Some(detail.to_owned()),
    }
}

fn parse_args(args: &[String]) -> Result<(bool, TrustCheckOptions)> {
    let mut compact = false;
    let mut opts = TrustCheckOptions::default();
    let mut i = 0usize;
    while i < args.len() {
        i += consume_flag(args, i, &mut compact, &mut opts)?;
    }
    Ok((compact, opts))
}

fn consume_flag(
    args: &[String],
    i: usize,
    compact: &mut bool,
    opts: &mut TrustCheckOptions,
) -> Result<usize> {
    match args[i].as_str() {
        "--compact" => {
            *compact = true;
            Ok(1)
        }
        "--json" => {
            *compact = false;
            Ok(1)
        }
        flag => consume_value_flag(args, i, flag, opts),
    }
}

fn consume_value_flag(
    args: &[String],
    i: usize,
    flag: &str,
    opts: &mut TrustCheckOptions,
) -> Result<usize> {
    let val = require_value(args, i, flag)?;
    match flag {
        "--checker" => opts.checker = Some(PathBuf::from(val)),
        "--expected-checker-sha256" => opts.expected_checker_sha256 = Some(val.to_owned()),
        "--authority" => opts.authority = Some(PathBuf::from(val)),
        "--expected-authority-sha256" => opts.expected_authority_sha256 = Some(val.to_owned()),
        other => return Err(format!("unknown trust-check option: {other}").into()),
    }
    Ok(2)
}

fn require_value<'a>(args: &'a [String], i: usize, flag: &str) -> Result<&'a str> {
    args.get(i + 1)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}").into())
}
