//! Zero-write `batch check` and guarded `batch disband` primitives.
//!
//! Never runs `git reset`, `git clean`, or deletes unrelated/unregistered branches or worktrees.

use super::{BatchManifest, PreparedRole, prepare::git_run};
use crate::{Result, config::WorkspaceMode, record::Phase, team};
use serde::Serialize;
use std::{fs, path::Path};

const CHECK_NOTE: &str = "zero-write batch check; never runs git reset/clean or mutates worktrees";

/// Zero-write readiness report emitted by `crewmoor batch check`.
#[derive(Clone, Debug, Serialize)]
pub struct BatchCheckReport {
    pub ok: bool,
    pub batch_id: String,
    pub repo: String,
    pub roles: Vec<RoleCheckReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
    pub note: &'static str,
}

/// Per-role worktree cleanliness and read-only boundary report.
#[derive(Clone, Debug, Serialize)]
pub struct RoleCheckReport {
    pub role: String,
    pub worktree: String,
    pub workspace_mode: WorkspaceMode,
    pub exists: bool,
    pub git_clean: bool,
    pub head_matches_base: Option<bool>,
}

/// Receipt emitted by `crewmoor batch disband` after safe cleanup.
#[derive(Clone, Debug, Serialize)]
pub struct BatchDisbandReport {
    pub disbanded: bool,
    pub batch_id: String,
    pub removed_worktrees: Vec<String>,
    pub removed_branches: Vec<String>,
}

/// Performs strictly zero-write verification of a prepared batch's worktrees, read-only role
/// invariants, and (when linked to `team_dir`) session-store termination & orphan ticket absence.
pub fn check_batch(batch_dir: &Path) -> Result<BatchCheckReport> {
    let manifest = load_manifest(batch_dir)?;
    let mut roles = Vec::with_capacity(manifest.roles.len());
    let mut violations = Vec::new();
    for role in &manifest.roles {
        roles.push(check_one_role(
            &manifest.repo,
            role,
            &manifest.base_sha,
            &mut violations,
        ));
    }
    if let Some(team_dir) = manifest.team_dir.as_deref() {
        check_linked_team(team_dir, &mut violations);
    }
    Ok(BatchCheckReport {
        ok: violations.is_empty(),
        batch_id: manifest.batch_id,
        repo: manifest.repo.display().to_string(),
        roles,
        violations,
        note: CHECK_NOTE,
    })
}

/// Verifies `check_batch(batch_dir)` passes with zero violations, then safely removes ONLY
/// worktrees, newly created branches, and directories registered in `batch.json`.
pub fn disband_batch(batch_dir: &Path) -> Result<BatchDisbandReport> {
    let report = check_batch(batch_dir)?;
    if !report.ok {
        return Err(format!(
            "refusing batch disband due to {} violation(s): {}",
            report.violations.len(),
            report.violations.join("; ")
        )
        .into());
    }
    let manifest = load_manifest(batch_dir)?;
    let mut removed_worktrees = Vec::new();
    let mut removed_branches = Vec::new();
    for role in &manifest.roles {
        remove_registered_role(
            &manifest.repo,
            role,
            &mut removed_worktrees,
            &mut removed_branches,
        )?;
    }
    fs::remove_dir_all(batch_dir)?;
    Ok(BatchDisbandReport {
        disbanded: true,
        batch_id: manifest.batch_id,
        removed_worktrees,
        removed_branches,
    })
}

fn load_manifest(batch_dir: &Path) -> Result<BatchManifest> {
    let path = batch_dir.join("batch.json");
    let file = crate::message::verify_handoff::open_regular_nofollow(&path)?;
    let bytes = crate::fs_util::read_bounded(file, 1_048_576, "batch manifest")?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn check_one_role(
    repo: &Path,
    role: &PreparedRole,
    base_sha: &str,
    violations: &mut Vec<String>,
) -> RoleCheckReport {
    if !role.worktree.is_dir() {
        violations.push(format!(
            "role {} worktree missing: {}",
            role.role,
            role.worktree.display()
        ));
        return missing_role_report(role);
    }
    let git_clean = check_worktree_clean(role, violations);
    let head_matches_base = check_read_only_head(role, base_sha, violations);
    check_created_branch_merged(repo, role, base_sha, violations);
    RoleCheckReport {
        role: role.role.clone(),
        worktree: role.worktree.display().to_string(),
        workspace_mode: role.workspace_mode,
        exists: true,
        git_clean,
        head_matches_base,
    }
}

fn check_created_branch_merged(
    repo: &Path,
    role: &PreparedRole,
    base_sha: &str,
    violations: &mut Vec<String>,
) {
    if !role.created_branch {
        return;
    }
    let Some(branch) = role.branch.as_deref() else {
        return;
    };
    if !is_ancestor(repo, branch, base_sha) && !is_ancestor(repo, branch, "HEAD") {
        violations.push(format!(
            "role {} branch {} has unmerged commits",
            role.role, branch
        ));
    }
}

fn is_ancestor(repo: &Path, branch: &str, target: &str) -> bool {
    git_run(repo, &["merge-base", "--is-ancestor", branch, target]).is_ok()
}

fn missing_role_report(role: &PreparedRole) -> RoleCheckReport {
    RoleCheckReport {
        role: role.role.clone(),
        worktree: role.worktree.display().to_string(),
        workspace_mode: role.workspace_mode,
        exists: false,
        git_clean: false,
        head_matches_base: None,
    }
}

fn check_worktree_clean(role: &PreparedRole, violations: &mut Vec<String>) -> bool {
    match git_run(&role.worktree, &["status", "--porcelain"]) {
        Ok(out) if out.is_empty() => true,
        Ok(_) => {
            let tag = if role.workspace_mode == WorkspaceMode::ReadOnly {
                "read_only worktree has dirty/untracked writes"
            } else {
                "worktree has uncommitted or untracked changes"
            };
            violations.push(format!("role {}: {tag}", role.role));
            false
        }
        Err(err) => {
            violations.push(format!("role {} git status failed: {err}", role.role));
            false
        }
    }
}

fn check_read_only_head(
    role: &PreparedRole,
    base_sha: &str,
    violations: &mut Vec<String>,
) -> Option<bool> {
    if role.workspace_mode != WorkspaceMode::ReadOnly {
        return None;
    }
    match git_run(&role.worktree, &["rev-parse", "HEAD"]) {
        Ok(head) if head == base_sha => Some(true),
        Ok(head) => {
            violations.push(format!(
                "role {} read_only worktree HEAD drifted from {base_sha} to {head}",
                role.role
            ));
            Some(false)
        }
        Err(err) => {
            violations.push(format!("role {} rev-parse HEAD failed: {err}", role.role));
            Some(false)
        }
    }
}

fn check_linked_team(team_dir: &Path, violations: &mut Vec<String>) {
    let status = match team::status(team_dir) {
        Ok(s) => s,
        Err(err) => {
            violations.push(format!("linked team status unreadable: {err}"));
            return;
        }
    };
    for role in &status.roles {
        check_linked_role(role, violations);
    }
}

fn check_linked_role(role: &team::RoleStatus, violations: &mut Vec<String>) {
    check_linked_launch(role, violations);
    check_linked_session_store(role, violations);
    check_linked_antigravity(role, violations);
}

fn check_linked_launch(role: &team::RoleStatus, violations: &mut Vec<String>) {
    let safe = role.launch.status == "not_launched"
        || (role.launch.status == "recorded"
            && matches!(
                role.launch.phase,
                Some(Phase::Stopped | Phase::TargetRemoved | Phase::TargetStoppedHostRetained)
            ));
    if !safe {
        violations.push(format!(
            "role {} launch is active or unconfirmed (status={}, phase={:?})",
            role.role, role.launch.status, role.launch.phase
        ));
    }
}

fn check_linked_session_store(role: &team::RoleStatus, violations: &mut Vec<String>) {
    if !matches!(
        role.session_store.status,
        "ended" | "not_configured" | "unbound"
    ) {
        violations.push(format!(
            "role {} session_store status is {} (must be ended/not_configured/unbound)",
            role.role, role.session_store.status
        ));
    }
}

fn check_linked_antigravity(role: &team::RoleStatus, violations: &mut Vec<String>) {
    if let Some(tickets) = &role.antigravity_pending_tickets
        && tickets.has_pending != Some(false)
    {
        violations.push(format!(
            "role {} has pending or unreadable Antigravity tickets",
            role.role
        ));
    }
}

fn remove_registered_role(
    repo: &Path,
    role: &PreparedRole,
    removed_worktrees: &mut Vec<String>,
    removed_branches: &mut Vec<String>,
) -> Result<()> {
    let wt_str = role.worktree.to_string_lossy().into_owned();
    git_run(repo, &["worktree", "remove", &wt_str])?;
    removed_worktrees.push(wt_str);
    if role.created_branch
        && let Some(branch) = role.branch.as_deref()
    {
        git_run(repo, &["branch", "-d", branch])?;
        removed_branches.push(branch.to_owned());
    }
    Ok(())
}
