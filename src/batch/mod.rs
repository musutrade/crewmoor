//! Atomic batch & isolated worktree primitives (`crewmoor batch prepare | check | disband`, Issue #145).
//!
//! Replaces brittle external shell/Python batch glue with native Rust primitives:
//! - `prepare`: atomically creates isolated role worktrees/branches, renders rules with
//!   deterministic placeholder checking, validates rules & preflight probes via `tool-rule-hook`,
//!   mounts batch-private per-worktree git excludes (NEVER mutating shared `<repo>/.git/info/exclude`),
//!   and rolls back EVERY newly created worktree/branch/dir if any step fails.
//! - `check`: strictly zero-write verification of clean worktrees, read-only role integrity,
//!   terminated Codex/OpenCode `session_store`, and zero orphan Antigravity pending tickets.
//! - `disband`: runs `check` first (refusing dirty/active state without ever running `git reset`
//!   or `git clean`), then removes only the batch's own worktrees, newly created branches, and dir.

mod check;
mod prepare;

use crate::{Result, config::WorkspaceMode};
use serde::{Deserialize, Serialize};
use std::{path::Path, path::PathBuf};

pub use check::{BatchCheckReport, RoleCheckReport, check_batch, disband_batch};
pub use prepare::prepare_batch;

const USAGE: &str = "usage: crewmoor batch prepare SPEC_JSON [--json] | check BATCH_DIR [--json] | disband BATCH_DIR [--json]";

/// Input specification for `crewmoor batch prepare SPEC_JSON`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BatchPrepareSpec {
    pub batch_id: String,
    pub repo: PathBuf,
    pub base_ref: String,
    pub batch_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_contract: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_rule_hook: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_dir: Option<PathBuf>,
    pub roles: Vec<BatchRoleSpec>,
}

/// Per-role worktree, rules, and exclude specification inside [`BatchPrepareSpec`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BatchRoleSpec {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub workspace_mode: WorkspaceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_template: Option<PathBuf>,
    #[serde(default)]
    pub apply_restricted_overrides: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_profile: Option<String>,
}

/// Persistent manifest written atomically to `<batch_dir>/batch.json` after successful `prepare`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BatchManifest {
    pub schema_version: u32,
    pub batch_id: String,
    pub repo: PathBuf,
    pub base_sha: String,
    pub batch_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_dir: Option<PathBuf>,
    pub roles: Vec<PreparedRole>,
}

/// One prepared role entry recorded in [`BatchManifest`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedRole {
    pub role: String,
    pub worktree: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub created_branch: bool,
    pub workspace_mode: WorkspaceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_file: Option<PathBuf>,
}

/// CLI entrypoint for `crewmoor batch prepare | check | disband`.
pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    let (cmd, target) = parse_cli_args(args)?;
    let value = dispatch_batch(cmd, Path::new(target))?;
    let encoded = serde_json::to_string_pretty(&value)?;
    println!("{encoded}");
    Ok(())
}

fn dispatch_batch(cmd: &str, target: &Path) -> Result<serde_json::Value> {
    match cmd {
        "prepare" => Ok(serde_json::to_value(prepare_from_file(target)?)?),
        "check" => Ok(serde_json::to_value(check_batch(target)?)?),
        "disband" => Ok(serde_json::to_value(disband_batch(target)?)?),
        _ => Err(USAGE.into()),
    }
}

fn parse_cli_args(args: &[String]) -> Result<(&str, &str)> {
    match args {
        [cmd, target] => Ok((cmd.as_str(), target.as_str())),
        [cmd, target, flag] if flag == "--json" => Ok((cmd.as_str(), target.as_str())),
        [cmd, flag, target] if flag == "--json" => Ok((cmd.as_str(), target.as_str())),
        _ => Err(USAGE.into()),
    }
}

fn prepare_from_file(spec_path: &Path) -> Result<BatchManifest> {
    let file = crate::message::verify_handoff::open_regular_nofollow(spec_path)?;
    let bytes = crate::fs_util::read_bounded(file, 1_048_576, "batch spec")?;
    let spec: BatchPrepareSpec = serde_json::from_slice(&bytes)?;
    prepare_batch(&spec)
}
