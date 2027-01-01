//! Zero-guessing, strictly read-only objective fact verifier for typed handoff claims
//! (`crewmoor message verify-handoff` and optional send-time fact attachment, Issue #144).
//!
//! Performs deterministic local/git checks only:
//! - Verifies `base_sha` and `head_sha` exist as commits in `repo` with `base_sha` an ancestor of `head_sha`.
//! - Verifies declared `evidence_files` and gate `log_path` entries are regular files (FIFO-safe &
//!   symlink-safe via `O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`) matching declared SHA-256.
//! - Verifies CRAP / diff-scoped gate commands and scopes cover `base_sha..head_sha`, catching
//!   `--base HEAD` bypasses and shrunk base/head commit ranges.
//!
//! Never invokes an LLM, never mutates the repository, never auto-rejects or re-dispatches tasks,
//! and always preserves `business_completion: "unknown"`.

use super::{
    Message,
    handoff::{EvidenceFileClaim, GateCheckClaim, HandoffClaim, HandoffKind, HandoffVerdict},
};
use crate::{
    Result,
    authority::{codec::normalize_sha256, sha256::Sha256},
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    fs::File,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

#[cfg(target_os = "linux")]
use std::{
    ffi::CString,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
};

const MAX_EVIDENCE_FILE_BYTES: u64 = 64 * 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
const VERIFY_NOTE: &str =
    "objective local/git fact verification only; does not infer business completion or auto-reject";

/// Deterministic verification status for one fact check or an overall handoff claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    Verified,
    Mismatch,
    Unverified,
}

impl fmt::Display for VerificationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Verified => "verified",
            Self::Mismatch => "mismatch",
            Self::Unverified => "unverified",
        })
    }
}

/// One deterministic objective check entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FactCheck {
    pub check: String,
    pub status: VerificationStatus,
    pub detail: String,
}

/// Complete objective verification report for one [`HandoffClaim`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HandoffVerification {
    pub overall: VerificationStatus,
    pub kind: HandoffKind,
    pub verdict: HandoffVerdict,
    pub repo: String,
    pub base_sha: String,
    pub head_sha: String,
    pub business_completion: &'static str,
    pub note: &'static str,
    pub checks: Vec<FactCheck>,
}

struct GitContext {
    repo: PathBuf,
    base_full: Option<String>,
    head_full: Option<String>,
}

/// Verifies the optional `handoff` claim attached to a [`Message`], failing if absent or malformed.
pub fn verify_message_handoff(message: &Message) -> Result<HandoffVerification> {
    message.validate()?;
    let claim = message
        .handoff
        .as_ref()
        .ok_or("message does not contain a typed handoff claim")?;
    Ok(verify_handoff(claim))
}

/// Verifies the optional `handoff` claim attached to a [`Message`] while enforcing the sender
/// role's configured `workspace_mode` from `binding.config.team_config` when present.
pub fn verify_message_handoff_with_binding(
    binding: &super::Binding,
    message: &Message,
) -> Result<HandoffVerification> {
    message.validate()?;
    let claim = message
        .handoff
        .as_ref()
        .ok_or("message does not contain a typed handoff claim")?;
    let configured_mode = resolve_sender_workspace_mode(binding, &message.from)?;
    Ok(verify_handoff_for_role(claim, configured_mode))
}

/// Runs all deterministic read-only git, file SHA-256, and CRAP-scope checks on a [`HandoffClaim`].
pub fn verify_handoff(claim: &HandoffClaim) -> HandoffVerification {
    verify_handoff_for_role(claim, None)
}

/// Runs [`verify_handoff`] while enforcing an optional configured sender `workspace_mode` from
/// `team.json` so a `read_only` role cannot bypass cleanliness checks by omitting `workspace_mode`.
pub fn verify_handoff_for_role(
    claim: &HandoffClaim,
    configured_mode: Option<crate::config::WorkspaceMode>,
) -> HandoffVerification {
    let mut checks = Vec::new();
    let git = verify_git_claims(claim, &mut checks);
    verify_workspace_mode(
        &git.repo,
        claim.workspace_mode,
        configured_mode,
        &mut checks,
    );
    verify_evidence_files(&git.repo, &claim.evidence_files, &mut checks);
    verify_gate_checks(&git, claim, &mut checks);
    let overall = aggregate_overall(claim, &checks);
    HandoffVerification {
        overall,
        kind: claim.kind,
        verdict: claim.verdict,
        repo: claim.repo.clone(),
        base_sha: claim.base_sha.clone(),
        head_sha: claim.head_sha.clone(),
        business_completion: "unknown",
        note: VERIFY_NOTE,
        checks,
    }
}

pub(super) fn resolve_sender_workspace_mode(
    binding: &super::Binding,
    sender: &str,
) -> Result<Option<crate::config::WorkspaceMode>> {
    let Some(team_path) = binding.config.team_config.as_deref() else {
        return Ok(None);
    };
    let file = open_regular_nofollow(team_path)?;
    let bytes = crate::fs_util::read_bounded(file, 1_048_576, "team config")?;
    let team: crate::team::Team = serde_json::from_slice(&bytes)?;
    Ok(Some(team.role(sender)?.workspace_mode))
}

pub(super) fn config_error_verification(claim: &HandoffClaim, detail: &str) -> HandoffVerification {
    let mut report = verify_handoff_for_role(claim, None);
    push_check(
        &mut report.checks,
        "workspace_mode_config",
        VerificationStatus::Mismatch,
        format!("cannot verify configured role workspace_mode from team.json: {detail}"),
    );
    report.overall = VerificationStatus::Mismatch;
    report
}

fn verify_workspace_mode(
    repo: &Path,
    claim_mode: crate::config::WorkspaceMode,
    configured_mode: Option<crate::config::WorkspaceMode>,
    checks: &mut Vec<FactCheck>,
) {
    if configured_mode == Some(crate::config::WorkspaceMode::ReadOnly) {
        if claim_mode != crate::config::WorkspaceMode::ReadOnly {
            push_check(
                checks,
                "workspace_mode_claim",
                VerificationStatus::Mismatch,
                "configured read_only role claimed workspace_mode=read_write",
            );
        }
        verify_read_only_workspace(repo, checks);
    } else if claim_mode == crate::config::WorkspaceMode::ReadOnly {
        verify_read_only_workspace(repo, checks);
    }
}

fn verify_read_only_workspace(repo: &Path, checks: &mut Vec<FactCheck>) {
    match git_output(repo, &["status", "--porcelain"]) {
        Ok(out) if out.is_empty() => push_check(
            checks,
            "workspace_read_only",
            VerificationStatus::Verified,
            "read_only worktree has zero dirty or untracked writes",
        ),
        Ok(_) => push_check(
            checks,
            "workspace_read_only",
            VerificationStatus::Mismatch,
            "read_only worktree has dirty or untracked writes",
        ),
        Err(detail) => push_check(
            checks,
            "workspace_read_only",
            VerificationStatus::Mismatch,
            format!("cannot verify read_only worktree cleanliness: {detail}"),
        ),
    }
}

/// Renders a concise multi-line human-readable verification summary for `--compact`.
pub fn format_verification_compact(report: &HandoffVerification) -> String {
    let mut lines = vec![format!(
        "交接验真：{} · {} · 自述结论={} · 范围={}..{}",
        report.overall,
        report.kind,
        report.verdict,
        short_sha(&report.base_sha),
        short_sha(&report.head_sha),
    )];
    for item in &report.checks {
        lines.push(format!(
            "  [{}] {}: {}",
            item.status, item.check, item.detail
        ));
    }
    lines.push(
        "业务完成：unknown（客观验真仅核对本地与 Git 事实，不自动打回或推断业务完成）".into(),
    );
    lines.join("\n")
}

fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn aggregate_overall(claim: &HandoffClaim, checks: &[FactCheck]) -> VerificationStatus {
    if checks
        .iter()
        .any(|c| c.status == VerificationStatus::Mismatch)
    {
        return VerificationStatus::Mismatch;
    }
    if checks
        .iter()
        .any(|c| c.status == VerificationStatus::Unverified)
    {
        return VerificationStatus::Unverified;
    }
    if claim.evidence_files.is_empty() && claim.gate_checks.is_empty() {
        return VerificationStatus::Unverified;
    }
    VerificationStatus::Verified
}

fn push_check(
    checks: &mut Vec<FactCheck>,
    check: impl Into<String>,
    status: VerificationStatus,
    detail: impl Into<String>,
) {
    checks.push(FactCheck {
        check: check.into(),
        status,
        detail: detail.into(),
    });
}

// ── Git repository, commit existence, and ancestry verification ─────────────

fn verify_git_claims(claim: &HandoffClaim, checks: &mut Vec<FactCheck>) -> GitContext {
    let repo = PathBuf::from(&claim.repo);
    if !repo.is_absolute() || !repo.is_dir() {
        push_check(
            checks,
            "git_repo",
            VerificationStatus::Mismatch,
            format!("repository directory missing or relative: {}", claim.repo),
        );
        return GitContext {
            repo,
            base_full: None,
            head_full: None,
        };
    }
    if !is_git_worktree(&repo) {
        push_check(
            checks,
            "git_repo",
            VerificationStatus::Mismatch,
            format!("path is not a git repository: {}", claim.repo),
        );
        return GitContext {
            repo,
            base_full: None,
            head_full: None,
        };
    }
    push_check(
        checks,
        "git_repo",
        VerificationStatus::Verified,
        format!("git repository verified: {}", claim.repo),
    );
    let base_full = verify_commit(&repo, &claim.base_sha, "git_base_sha", checks);
    let head_full = verify_commit(&repo, &claim.head_sha, "git_head_sha", checks);
    if let (Some(base), Some(head)) = (base_full.as_deref(), head_full.as_deref()) {
        verify_ancestry(&repo, base, head, checks);
    }
    GitContext {
        repo,
        base_full,
        head_full,
    }
}

fn is_git_worktree(repo: &Path) -> bool {
    git_output(repo, &["rev-parse", "--git-dir"]).is_ok()
}

fn verify_commit(
    repo: &Path,
    sha: &str,
    label: &str,
    checks: &mut Vec<FactCheck>,
) -> Option<String> {
    let spec = format!("{sha}^{{commit}}");
    match git_output(repo, &["rev-parse", "--verify", "--end-of-options", &spec]) {
        Ok(full) => {
            push_check(
                checks,
                label,
                VerificationStatus::Verified,
                format!("commit {full} exists"),
            );
            Some(full)
        }
        Err(detail) => {
            push_check(
                checks,
                label,
                VerificationStatus::Mismatch,
                format!("commit {sha} not found in repo: {detail}"),
            );
            None
        }
    }
}

fn verify_ancestry(repo: &Path, base: &str, head: &str, checks: &mut Vec<FactCheck>) {
    match git_is_ancestor(repo, base, head) {
        Ok(true) => push_check(
            checks,
            "git_ancestry",
            VerificationStatus::Verified,
            format!("{} is an ancestor of {}", short_sha(base), short_sha(head)),
        ),
        Ok(false) => push_check(
            checks,
            "git_ancestry",
            VerificationStatus::Mismatch,
            format!(
                "{} is not an ancestor of {}",
                short_sha(base),
                short_sha(head)
            ),
        ),
        Err(detail) => push_check(
            checks,
            "git_ancestry",
            VerificationStatus::Unverified,
            detail,
        ),
    }
}

fn git_output(repo: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo).args(args);
    let out =
        crate::transport::output_piped(&mut cmd, GIT_TIMEOUT).map_err(|err| err.to_string())?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("git exited with {}", out.status)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn git_is_ancestor(repo: &Path, anc: &str, desc: &str) -> std::result::Result<bool, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", anc, desc]);
    let out =
        crate::transport::output_piped(&mut cmd, GIT_TIMEOUT).map_err(|err| err.to_string())?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!("git merge-base exited with {}", out.status)),
    }
}

// ── FIFO-safe & symlink-safe regular-file SHA-256 verification ──────────────

fn verify_evidence_files(repo: &Path, files: &[EvidenceFileClaim], checks: &mut Vec<FactCheck>) {
    for entry in files {
        let label = format!("evidence_file:{}", entry.path);
        verify_regular_file_digest(repo, &entry.path, &entry.sha256, &label, checks);
    }
}

fn verify_regular_file_digest(
    repo: &Path,
    raw_path: &str,
    expected_hex: &str,
    label: &str,
    checks: &mut Vec<FactCheck>,
) {
    let Ok(expected) = normalize_sha256(expected_hex) else {
        push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            "declared SHA-256 is not 64 hex characters",
        );
        return;
    };
    let resolved = match resolve_safe_path(repo, raw_path) {
        Ok(path) => path,
        Err(msg) => {
            push_check(checks, label, VerificationStatus::Mismatch, msg);
            return;
        }
    };
    match hash_regular_file_nofollow(&resolved) {
        Ok(actual) if actual == expected => push_check(
            checks,
            label,
            VerificationStatus::Verified,
            format!("SHA-256 matched ({})", short_sha(&actual)),
        ),
        Ok(actual) => push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            format!("SHA-256 mismatch: expected {expected}, actual {actual}"),
        ),
        Err(detail) => push_check(checks, label, VerificationStatus::Mismatch, detail),
    }
}

fn resolve_safe_path(repo: &Path, raw: &str) -> std::result::Result<PathBuf, String> {
    let candidate = Path::new(raw);
    if candidate.is_absolute() {
        return Ok(candidate.to_path_buf());
    }
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!("relative path must not traverse '..': {raw}"));
    }
    Ok(repo.join(candidate))
}

/// Opens `path` once without following symlinks and without blocking on FIFOs,
/// verifies `S_ISREG` and size cap, and streams bytes into pure-Rust SHA-256.
pub(crate) fn hash_regular_file_nofollow(path: &Path) -> std::result::Result<String, String> {
    let mut file = open_regular_nofollow(path)?;
    hash_open_file(&mut file)
}

/// Streams an already-opened regular file descriptor into pure-Rust SHA-256 under the size cap.
pub(crate) fn hash_open_file(file: &mut File) -> std::result::Result<String, String> {
    hash_open_file_capped(file, MAX_EVIDENCE_FILE_BYTES)
}

/// Streams an already-opened regular file descriptor into pure-Rust SHA-256 under `max_bytes`.
pub(crate) fn hash_open_file_capped(
    file: &mut File,
    max_bytes: u64,
) -> std::result::Result<String, String> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        let n = read_retry_eintr(file, &mut buf).map_err(|e| format!("read error: {e}"))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(format!("file exceeds {max_bytes} bytes"));
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

fn read_retry_eintr(src: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match src.read(buf) {
            Ok(n) => return Ok(n),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

pub(crate) fn open_regular_nofollow(path: &Path) -> std::result::Result<File, String> {
    open_regular_nofollow_capped(path, MAX_EVIDENCE_FILE_BYTES)
}

pub(crate) fn open_regular_nofollow_capped(
    path: &Path,
    max_bytes: u64,
) -> std::result::Result<File, String> {
    #[cfg(target_os = "linux")]
    {
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| format!("invalid NUL byte in path: {}", path.display()))?;
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        // SAFETY: `cpath` is a valid NUL-terminated C string; `open` returns an owned fd or -1.
        let raw = unsafe { libc::open(cpath.as_ptr(), flags) };
        if raw < 0 {
            return Err(format_open_error(path, io::Error::last_os_error()));
        }
        // SAFETY: `raw` is a freshly opened valid file descriptor.
        let file = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
        verify_regular_fd(path, file, max_bytes)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (path, max_bytes);
        Err("nofollow regular-file verification requires Linux".into())
    }
}

#[cfg(target_os = "linux")]
fn format_open_error(path: &Path, err: io::Error) -> String {
    if err.raw_os_error() == Some(libc::ELOOP) {
        return format!("symlink rejected: {}", path.display());
    }
    format!("cannot open {}: {err}", path.display())
}

#[cfg(target_os = "linux")]
fn verify_regular_fd(path: &Path, file: File, max_bytes: u64) -> std::result::Result<File, String> {
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "not a regular file (FIFO/dir/special rejected): {}",
            path.display()
        ));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "file exceeds {max_bytes} bytes: {}",
            path.display()
        ));
    }
    Ok(file)
}

// ── Gate check exit code, log SHA-256, and CRAP/diff scope verification ─────

fn verify_gate_checks(git: &GitContext, claim: &HandoffClaim, checks: &mut Vec<FactCheck>) {
    for gate in &claim.gate_checks {
        verify_gate_exit(claim.verdict, gate, checks);
        verify_gate_log(&git.repo, gate, checks);
        if is_crap_or_diff_gate(gate) {
            verify_crap_scope(git, gate, checks);
        }
    }
}

fn verify_gate_exit(verdict: HandoffVerdict, gate: &GateCheckClaim, checks: &mut Vec<FactCheck>) {
    let label = format!("gate_exit:{}", gate.name);
    if verdict == HandoffVerdict::Pass && gate.exit_code != 0 {
        push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            format!("verdict is pass but gate exited with {}", gate.exit_code),
        );
        return;
    }
    push_check(
        checks,
        label,
        VerificationStatus::Verified,
        format!(
            "exit_code={} consistent with verdict={verdict}",
            gate.exit_code
        ),
    );
}

fn verify_gate_log(repo: &Path, gate: &GateCheckClaim, checks: &mut Vec<FactCheck>) {
    let label = format!("gate_log:{}", gate.name);
    let Some(path) = gate.log_path.as_deref() else {
        push_check(
            checks,
            label,
            VerificationStatus::Unverified,
            "log_path omitted; log contents unverified",
        );
        return;
    };
    let Some(sha) = gate.log_sha256.as_deref() else {
        push_check(
            checks,
            label,
            VerificationStatus::Unverified,
            format!("log_sha256 omitted for {path}"),
        );
        return;
    };
    verify_regular_file_digest(repo, path, sha, &label, checks);
}

fn is_crap_or_diff_gate(gate: &GateCheckClaim) -> bool {
    let name = gate.name.to_ascii_lowercase();
    let cmd = gate.command.to_ascii_lowercase();
    name.contains("crap")
        || name.contains("quality")
        || cmd.contains("crap")
        || cmd.contains("--base")
        || cmd.contains("tools/quality")
}

fn verify_crap_scope(git: &GitContext, gate: &GateCheckClaim, checks: &mut Vec<FactCheck>) {
    let label = format!("gate_scope:{}", gate.name);
    let cmd_tokens: Vec<&str> = gate.command.split_whitespace().collect();
    let base_flags = extract_base_flags(&cmd_tokens);
    let scope_range = extract_dot_range_str(&gate.scope);
    if !base_flags.is_empty() {
        verify_all_base_flags(git, &base_flags, scope_range, &label, checks);
        return;
    }
    let range_arg = extract_dot_range(&cmd_tokens).or(scope_range);
    if let Some((start_ref, end_ref)) = range_arg {
        verify_explicit_range(git, start_ref, end_ref, &label, checks);
        return;
    }
    verify_fallback_crap_scope(gate, &label, checks);
}

fn verify_all_base_flags(
    git: &GitContext,
    base_flags: &[&str],
    scope_range: Option<(&str, &str)>,
    label: &str,
    checks: &mut Vec<FactCheck>,
) {
    for &base_ref in base_flags {
        verify_incremental_base_ref(git, base_ref, label, checks);
    }
    if let Some((start_ref, end_ref)) = scope_range {
        verify_explicit_range(git, start_ref, end_ref, label, checks);
    }
}

fn verify_fallback_crap_scope(gate: &GateCheckClaim, label: &str, checks: &mut Vec<FactCheck>) {
    if is_full_workspace_gate(&gate.command, &gate.scope) {
        push_check(
            checks,
            label,
            VerificationStatus::Verified,
            "full-workspace quality/CRAP gate covers entire base_sha..head_sha",
        );
        return;
    }
    push_check(
        checks,
        label,
        VerificationStatus::Unverified,
        format!(
            "cannot determine CRAP commit range from command/scope ({})",
            gate.scope
        ),
    );
}

fn is_full_workspace_gate(command: &str, scope: &str) -> bool {
    let cmd_low = command.to_ascii_lowercase();
    let scope_low = scope.trim().to_ascii_lowercase();
    let full_scope = matches!(
        scope_low.as_str(),
        "full" | "workspace" | "all" | "full-workspace"
    );
    let full_cmd = cmd_low.contains("tools/quality") && cmd_low.contains("verify");
    full_scope || full_cmd
}

fn extract_base_flags<'a>(tokens: &[&'a str]) -> Vec<&'a str> {
    let mut flags = Vec::new();
    for (idx, tok) in tokens.iter().enumerate() {
        if let Some(val) = tok.strip_prefix("--base=") {
            flags.push(trim_shell_quotes(val));
        } else if *tok == "--base"
            && let Some(next) = tokens.get(idx + 1)
        {
            flags.push(trim_shell_quotes(next));
        }
    }
    flags
}

fn extract_dot_range<'a>(tokens: &[&'a str]) -> Option<(&'a str, &'a str)> {
    for tok in tokens {
        if let Some(pair) = parse_commit_range(trim_shell_quotes(tok)) {
            return Some(pair);
        }
    }
    None
}

fn extract_dot_range_str(text: &str) -> Option<(&str, &str)> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    extract_dot_range(&tokens)
}

fn parse_commit_range(tok: &str) -> Option<(&str, &str)> {
    if tok.contains("://") {
        return None;
    }
    let (left, right) = tok.split_once("...").or_else(|| tok.split_once(".."))?;
    if is_invalid_ref_token(left) || is_invalid_ref_token(right) {
        return None;
    }
    Some((left, right))
}

fn is_invalid_ref_token(part: &str) -> bool {
    part.is_empty() || part.starts_with('.') || part.ends_with('/') || part.starts_with('/')
}

fn trim_shell_quotes(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, '\'' | '"'))
}

fn is_head_cheat_ref(r: &str) -> bool {
    matches!(r, "HEAD" | "@" | "HEAD~0" | "HEAD^0")
}

fn verify_incremental_base_ref(
    git: &GitContext,
    base_ref: &str,
    label: &str,
    checks: &mut Vec<FactCheck>,
) {
    if is_head_cheat_ref(base_ref) {
        push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            format!(
                "CRAP gate uses --base {base_ref}, bypassing base_sha..head_sha incremental coverage"
            ),
        );
        return;
    }
    let (Some(claim_base), Some(claim_head)) = (git.base_full.as_deref(), git.head_full.as_deref())
    else {
        push_check(
            checks,
            label,
            VerificationStatus::Unverified,
            format!("cannot verify --base {base_ref} without valid base_sha and head_sha"),
        );
        return;
    };
    let spec = format!("{base_ref}^{{commit}}");
    let Ok(resolved_base) = git_output(
        &git.repo,
        &["rev-parse", "--verify", "--end-of-options", &spec],
    ) else {
        push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            format!("CRAP --base ref {base_ref} does not resolve to a commit"),
        );
        return;
    };
    check_base_covers_range(
        &git.repo,
        &resolved_base,
        claim_base,
        claim_head,
        base_ref,
        label,
        checks,
    );
}

fn check_base_covers_range(
    repo: &Path,
    resolved_base: &str,
    claim_base: &str,
    claim_head: &str,
    raw_ref: &str,
    label: &str,
    checks: &mut Vec<FactCheck>,
) {
    if claim_base != claim_head && resolved_base == claim_head {
        push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            format!("CRAP --base {raw_ref} resolves to head_sha, leaving zero diff coverage"),
        );
        return;
    }
    match git_is_ancestor(repo, resolved_base, claim_base) {
        Ok(true) => push_check(
            checks,
            label,
            VerificationStatus::Verified,
            format!(
                "CRAP --base {raw_ref} ({}) covers base_sha..head_sha",
                short_sha(resolved_base)
            ),
        ),
        Ok(false) => push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            format!(
                "CRAP --base {raw_ref} ({}) shrinks scope past base_sha ({})",
                short_sha(resolved_base),
                short_sha(claim_base)
            ),
        ),
        Err(detail) => push_check(checks, label, VerificationStatus::Unverified, detail),
    }
}

fn verify_explicit_range(
    git: &GitContext,
    start_ref: &str,
    end_ref: &str,
    label: &str,
    checks: &mut Vec<FactCheck>,
) {
    if is_head_cheat_ref(start_ref) && is_head_cheat_ref(end_ref) {
        push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            format!("CRAP range {start_ref}..{end_ref} is an empty HEAD..HEAD range"),
        );
        return;
    }
    let (Some(claim_base), Some(claim_head)) = (git.base_full.as_deref(), git.head_full.as_deref())
    else {
        push_check(
            checks,
            label,
            VerificationStatus::Unverified,
            "cannot verify explicit CRAP range without valid base_sha and head_sha",
        );
        return;
    };
    let start_spec = format!("{start_ref}^{{commit}}");
    let end_spec = format!("{end_ref}^{{commit}}");
    let (Ok(start_full), Ok(end_full)) = (
        git_output(
            &git.repo,
            &["rev-parse", "--verify", "--end-of-options", &start_spec],
        ),
        git_output(
            &git.repo,
            &["rev-parse", "--verify", "--end-of-options", &end_spec],
        ),
    ) else {
        push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            format!("CRAP range {start_ref}..{end_ref} contains unresolved commit ref"),
        );
        return;
    };
    check_explicit_range_bounds(
        &git.repo,
        &start_full,
        &end_full,
        claim_base,
        claim_head,
        label,
        checks,
    );
}

fn check_explicit_range_bounds(
    repo: &Path,
    start_full: &str,
    end_full: &str,
    claim_base: &str,
    claim_head: &str,
    label: &str,
    checks: &mut Vec<FactCheck>,
) {
    let base_ok = git_is_ancestor(repo, start_full, claim_base).unwrap_or(false);
    let head_ok = git_is_ancestor(repo, claim_head, end_full).unwrap_or(false);
    if base_ok && head_ok {
        push_check(
            checks,
            label,
            VerificationStatus::Verified,
            format!(
                "CRAP range {}..{} covers base_sha..head_sha",
                short_sha(start_full),
                short_sha(end_full)
            ),
        );
    } else {
        push_check(
            checks,
            label,
            VerificationStatus::Mismatch,
            format!(
                "CRAP range {}..{} does not cover base_sha..head_sha ({}..{})",
                short_sha(start_full),
                short_sha(end_full),
                short_sha(claim_base),
                short_sha(claim_head)
            ),
        );
    }
}
