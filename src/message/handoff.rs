//! Backward-compatible typed handoff claim schema and structural validation (Issue #144).
//!
//! Typed handoff claims are strictly business-message metadata attached via the optional
//! `Message.handoff` field. They never replace native Hook status, never authorize dispatch,
//! and never impersonate CrewMoor system notices.

use crate::Result;
use serde::{Deserialize, Serialize};
use std::fmt;

const MAX_REPO_LEN: usize = 4096;
const MAX_PATH_LEN: usize = 4096;
const MAX_TEXT_LEN: usize = 4096;
const MAX_EVIDENCE_FILES: usize = 64;
const MAX_GATE_CHECKS: usize = 64;

/// Structured role handoff category carried on an optional `Message.handoff` claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffKind {
    DevHandoff,
    AuditVerdict,
    ReleaseReceipt,
}

impl fmt::Display for HandoffKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DevHandoff => "dev_handoff",
            Self::AuditVerdict => "audit_verdict",
            Self::ReleaseReceipt => "release_receipt",
        })
    }
}

/// Sender-claimed verdict attached to a typed handoff (treated as unverified claim until checked).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffVerdict {
    Pass,
    Fail,
    Blocked,
}

impl fmt::Display for HandoffVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Blocked => "blocked",
        })
    }
}

/// One declared local evidence artifact with its expected lowercase SHA-256 digest.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceFileClaim {
    pub path: String,
    pub sha256: String,
}

/// One declared verification gate run (command, scope, exit code, and optional log digest).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateCheckClaim {
    pub name: String,
    pub command: String,
    pub scope: String,
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_sha256: Option<String>,
}

/// Optional machine-verifiable business handoff claim attached to [`super::Message`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffClaim {
    pub kind: HandoffKind,
    pub repo: String,
    pub base_sha: String,
    pub head_sha: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_files: Vec<EvidenceFileClaim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gate_checks: Vec<GateCheckClaim>,
    pub verdict: HandoffVerdict,
    #[serde(
        default,
        skip_serializing_if = "crate::config::WorkspaceMode::is_default"
    )]
    pub workspace_mode: crate::config::WorkspaceMode,
}

impl HandoffClaim {
    /// Validates structural bounds and safe identifier/digest syntax without reading disk or git.
    pub fn validate(&self) -> Result<()> {
        validate_safe_field(&self.repo, "handoff.repo", MAX_REPO_LEN)?;
        validate_git_sha(&self.base_sha, "handoff.base_sha")?;
        validate_git_sha(&self.head_sha, "handoff.head_sha")?;
        validate_evidence_list(&self.evidence_files)?;
        validate_gate_list(&self.gate_checks)
    }

    /// Formats a concise human-readable business-claim block (explicitly marked unverified).
    pub fn render_summary(&self) -> String {
        format!(
            "类型：{} · 自述结论：{}\n仓库：{}\n提交范围：{}..{}\n声明证据：{} 个文件 · {} 项门禁",
            self.kind,
            self.verdict,
            self.repo,
            short_sha(&self.base_sha),
            short_sha(&self.head_sha),
            self.evidence_files.len(),
            self.gate_checks.len(),
        )
    }
}

fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn validate_safe_field(value: &str, label: &str, max_len: usize) -> Result<()> {
    let trimmed = value.trim();
    if trimmed.is_empty() || value.len() > max_len {
        return Err(format!("{label} must have 1..={max_len} non-blank bytes").into());
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{label} must not contain control characters").into());
    }
    Ok(())
}

fn validate_git_sha(sha: &str, label: &str) -> Result<()> {
    let valid_len = (7..=64).contains(&sha.len());
    if !valid_len || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{label} must be 7..=64 hexadecimal characters").into());
    }
    Ok(())
}

fn validate_sha256_field(hex: &str, label: &str) -> Result<()> {
    crate::authority::codec::normalize_sha256(hex)
        .map(|_| ())
        .map_err(|_| format!("{label} must be 64 hexadecimal characters").into())
}

fn validate_evidence_list(files: &[EvidenceFileClaim]) -> Result<()> {
    if files.len() > MAX_EVIDENCE_FILES {
        return Err(format!("handoff.evidence_files exceeds {MAX_EVIDENCE_FILES} entries").into());
    }
    for entry in files {
        validate_safe_field(&entry.path, "handoff.evidence_files[].path", MAX_PATH_LEN)?;
        validate_sha256_field(&entry.sha256, "handoff.evidence_files[].sha256")?;
    }
    Ok(())
}

fn validate_gate_list(gates: &[GateCheckClaim]) -> Result<()> {
    if gates.len() > MAX_GATE_CHECKS {
        return Err(format!("handoff.gate_checks exceeds {MAX_GATE_CHECKS} entries").into());
    }
    for gate in gates {
        validate_one_gate(gate)?;
    }
    Ok(())
}

fn validate_one_gate(gate: &GateCheckClaim) -> Result<()> {
    validate_safe_field(&gate.name, "handoff.gate_checks[].name", 256)?;
    validate_safe_field(&gate.command, "handoff.gate_checks[].command", MAX_TEXT_LEN)?;
    validate_safe_field(&gate.scope, "handoff.gate_checks[].scope", 512)?;
    validate_gate_log(gate.log_path.as_deref(), gate.log_sha256.as_deref())
}

fn validate_gate_log(log_path: Option<&str>, log_sha256: Option<&str>) -> Result<()> {
    if let Some(path) = log_path {
        validate_safe_field(path, "handoff.gate_checks[].log_path", MAX_PATH_LEN)?;
    } else if log_sha256.is_some() {
        return Err("handoff.gate_checks[].log_sha256 requires log_path".into());
    }
    if let Some(sha) = log_sha256 {
        validate_sha256_field(sha, "handoff.gate_checks[].log_sha256")?;
    }
    Ok(())
}
