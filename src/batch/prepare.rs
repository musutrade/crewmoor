//! Atomic `batch prepare` execution with batch-private per-worktree git excludes and
//! full automatic rollback on any partial failure.

use super::{BatchManifest, BatchPrepareSpec, BatchRoleSpec, PreparedRole};
use crate::{
    Result,
    project_contract::{
        ProbeExpect, ProbeSpec, ProjectContract, RestrictedRulesOverrides, load_and_validate,
        render_placeholders,
    },
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const GIT_TIMEOUT: Duration = Duration::from_secs(20);
const HOOK_TIMEOUT: Duration = Duration::from_secs(10);

struct RollbackState {
    repo: PathBuf,
    batch_dir: Option<PathBuf>,
    worktrees: Vec<PathBuf>,
    branches: Vec<String>,
}

impl RollbackState {
    fn new(repo: PathBuf) -> Self {
        Self {
            repo,
            batch_dir: None,
            worktrees: Vec::new(),
            branches: Vec::new(),
        }
    }

    fn rollback(&mut self) {
        for wt in self.worktrees.drain(..).rev() {
            let _ = git_run(
                &self.repo,
                &["worktree", "remove", "--force", &wt.to_string_lossy()],
            );
        }
        for branch in self.branches.drain(..).rev() {
            let _ = git_run(&self.repo, &["branch", "-D", &branch]);
        }
        if let Some(dir) = self.batch_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Atomically prepares isolated role worktrees, rendered rules, batch-private excludes, and
/// preflight probes. Automatically rolls back all newly created resources on any failure.
pub fn prepare_batch(spec: &BatchPrepareSpec) -> Result<BatchManifest> {
    validate_spec(spec)?;
    let contract = load_optional_contract(spec.project_contract.as_deref())?;
    let base_sha = resolve_base_sha(&spec.repo, &spec.base_ref)?;
    let mut rb = RollbackState::new(spec.repo.clone());
    match execute_prepare(spec, contract.as_ref(), &base_sha, &mut rb) {
        Ok(manifest) => Ok(manifest),
        Err(err) => {
            rb.rollback();
            Err(format!("batch prepare failed (rollback completed): {err}").into())
        }
    }
}

fn validate_spec(spec: &BatchPrepareSpec) -> Result<()> {
    crate::feedback::model::identifier(&spec.batch_id)?;
    crate::config::absolute(&spec.repo)?;
    crate::config::absolute(&spec.batch_dir)?;
    if spec.batch_dir.exists() {
        return Err(format!("batch_dir already exists: {}", spec.batch_dir.display()).into());
    }
    if spec.roles.is_empty() {
        return Err("batch spec requires at least one role".into());
    }
    validate_unique_roles(&spec.roles)
}

fn validate_unique_roles(roles: &[BatchRoleSpec]) -> Result<()> {
    let mut names = BTreeSet::new();
    let mut branches = BTreeSet::new();
    for role in roles {
        crate::config::name(&role.role)?;
        if !names.insert(role.role.as_str()) {
            return Err(format!("duplicate role in batch spec: {}", role.role).into());
        }
        if let Some(branch) = &role.branch {
            validate_branch_name(branch)?;
            if !branches.insert(branch.as_str()) {
                return Err(format!("duplicate branch in batch spec: {branch}").into());
            }
        }
    }
    Ok(())
}

fn validate_branch_name(branch: &str) -> Result<()> {
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.chars().any(char::is_whitespace)
    {
        return Err(format!("invalid batch branch name: {branch:?}").into());
    }
    Ok(())
}

fn load_optional_contract(path: Option<&Path>) -> Result<Option<ProjectContract>> {
    match path {
        Some(p) => Ok(Some(load_and_validate(p)?)),
        None => Ok(None),
    }
}

fn resolve_base_sha(repo: &Path, base_ref: &str) -> Result<String> {
    if base_ref.is_empty() || base_ref.starts_with('-') {
        return Err(format!("invalid base_ref: {base_ref:?}").into());
    }
    let spec = format!("{base_ref}^{{commit}}");
    git_run(repo, &["rev-parse", "--verify", "--end-of-options", &spec])
}

fn execute_prepare(
    spec: &BatchPrepareSpec,
    contract: Option<&ProjectContract>,
    base_sha: &str,
    rb: &mut RollbackState,
) -> Result<BatchManifest> {
    create_batch_dirs(&spec.batch_dir, rb)?;
    let mut prepared = Vec::with_capacity(spec.roles.len());
    for role in &spec.roles {
        prepared.push(prepare_one_role(spec, contract, base_sha, role, rb)?);
    }
    save_manifest(spec, base_sha, prepared)
}

fn create_batch_dirs(batch_dir: &Path, rb: &mut RollbackState) -> Result<()> {
    fs::create_dir_all(batch_dir)?;
    rb.batch_dir = Some(batch_dir.to_path_buf());
    for sub in ["worktrees", "rules", "excludes"] {
        fs::create_dir_all(batch_dir.join(sub))?;
    }
    Ok(())
}

fn save_manifest(
    spec: &BatchPrepareSpec,
    base_sha: &str,
    roles: Vec<PreparedRole>,
) -> Result<BatchManifest> {
    let manifest = BatchManifest {
        schema_version: 1,
        batch_id: spec.batch_id.clone(),
        repo: spec.repo.clone(),
        base_sha: base_sha.to_owned(),
        batch_dir: spec.batch_dir.clone(),
        team_dir: spec.team_dir.clone(),
        roles,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    crate::fs_util::write_new_atomic(&spec.batch_dir.join("batch.json"), &manifest_bytes)?;
    Ok(manifest)
}

fn prepare_one_role(
    spec: &BatchPrepareSpec,
    contract: Option<&ProjectContract>,
    base_sha: &str,
    role: &BatchRoleSpec,
    rb: &mut RollbackState,
) -> Result<PreparedRole> {
    let wt_path = spec.batch_dir.join("worktrees").join(&role.role);
    let created_branch =
        create_role_worktree(&spec.repo, &wt_path, base_sha, role.branch.as_deref(), rb)?;
    let exclude_file = setup_isolated_exclude(&spec.repo, &wt_path, &spec.batch_dir, role)?;
    let rules_path = render_and_validate_rules(spec, contract, role, &wt_path)?;
    run_role_probes(spec, contract, role, &wt_path, rules_path.as_deref())?;
    Ok(PreparedRole {
        role: role.role.clone(),
        worktree: wt_path,
        branch: role.branch.clone(),
        created_branch,
        workspace_mode: role.workspace_mode,
        rules_path,
        exclude_file,
    })
}

fn create_role_worktree(
    repo: &Path,
    wt_path: &Path,
    base_sha: &str,
    branch: Option<&str>,
    rb: &mut RollbackState,
) -> Result<bool> {
    let wt_str = wt_path.to_string_lossy();
    match branch {
        Some(b) => {
            git_run(repo, &["worktree", "add", "-b", b, &wt_str, base_sha])?;
            rb.worktrees.push(wt_path.to_path_buf());
            rb.branches.push(b.to_owned());
            Ok(true)
        }
        None => {
            git_run(repo, &["worktree", "add", "--detach", &wt_str, base_sha])?;
            rb.worktrees.push(wt_path.to_path_buf());
            Ok(false)
        }
    }
}

/// Mounts batch-private git excludes via per-worktree config (`extensions.worktreeConfig` +
/// `config --worktree core.excludesFile`) so shared `<repo>/.git/info/exclude` is NEVER touched.
fn setup_isolated_exclude(
    repo: &Path,
    wt_path: &Path,
    batch_dir: &Path,
    role: &BatchRoleSpec,
) -> Result<Option<PathBuf>> {
    if role.exclude_patterns.is_empty() {
        return Ok(None);
    }
    git_run(repo, &["config", "extensions.worktreeConfig", "true"])?;
    let exclude_path = batch_dir
        .join("excludes")
        .join(format!("{}.exclude", role.role));
    let mut body = String::new();
    for pat in &role.exclude_patterns {
        body.push_str(pat);
        body.push('\n');
    }
    crate::fs_util::write_new_atomic(&exclude_path, body.as_bytes())?;
    let ex_str = exclude_path.to_string_lossy();
    git_run(
        wt_path,
        &["config", "--worktree", "core.excludesFile", &ex_str],
    )?;
    Ok(Some(exclude_path))
}

fn render_and_validate_rules(
    spec: &BatchPrepareSpec,
    contract: Option<&ProjectContract>,
    role: &BatchRoleSpec,
    wt_path: &Path,
) -> Result<Option<PathBuf>> {
    let Some(tpl_path) = role.rules_template.as_deref() else {
        return Ok(None);
    };
    let mut doc = load_rendered_rules(tpl_path, spec, role, wt_path)?;
    maybe_apply_overrides(&mut doc, role.apply_restricted_overrides, contract)?;
    let out_path = write_role_rules(&spec.batch_dir, &role.role, &doc)?;
    if let Some(hook) = spec.tool_rule_hook.as_deref() {
        validate_rules_with_hook(hook, &out_path)?;
    }
    Ok(Some(out_path))
}

fn load_rendered_rules(
    tpl_path: &Path,
    spec: &BatchPrepareSpec,
    role: &BatchRoleSpec,
    wt_path: &Path,
) -> Result<Value> {
    let file = crate::message::verify_handoff::open_regular_nofollow(tpl_path)?;
    let raw = String::from_utf8(crate::fs_util::read_bounded(
        file,
        1_048_576,
        "rules template",
    )?)?;
    let rendered = substitute_role_vars(&raw, spec, role, wt_path)?;
    Ok(serde_json::from_str(&rendered)?)
}

fn maybe_apply_overrides(
    doc: &mut Value,
    apply: bool,
    contract: Option<&ProjectContract>,
) -> Result<()> {
    if apply && let Some(ov) = contract.and_then(|c| c.restricted_rules_overrides.as_ref()) {
        apply_restricted_overrides(doc, ov)?;
    }
    Ok(())
}

fn write_role_rules(batch_dir: &Path, role: &str, doc: &Value) -> Result<PathBuf> {
    let out_path = batch_dir.join("rules").join(format!("{role}.json"));
    crate::fs_util::write_new_atomic(&out_path, &serde_json::to_vec_pretty(doc)?)?;
    Ok(out_path)
}

fn substitute_role_vars(
    raw: &str,
    spec: &BatchPrepareSpec,
    role: &BatchRoleSpec,
    wt_path: &Path,
) -> Result<String> {
    let repo_s = spec.repo.to_string_lossy();
    let wt_s = wt_path.to_string_lossy();
    let target_dir = spec.batch_dir.join("target").join(&role.role);
    let target_s = target_dir.to_string_lossy();
    let mut vars = BTreeMap::new();
    vars.insert("REPO", repo_s.as_ref());
    vars.insert("WORKTREE", wt_s.as_ref());
    vars.insert("ROLE", role.role.as_str());
    vars.insert("BATCH_ID", spec.batch_id.as_str());
    vars.insert("TARGET_DIR", target_s.as_ref());
    render_placeholders(raw, &vars)
}

fn apply_restricted_overrides(doc: &mut Value, ov: &RestrictedRulesOverrides) -> Result<()> {
    let obj = doc
        .as_object_mut()
        .ok_or("rules document must be a JSON object")?;
    let entries = obj
        .entry("entries")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("rules.entries must be an array")?;
    for prefix in &ov.remove_argv_prefixes {
        entries.retain(|e| !matches_argv_prefix(e, prefix));
    }
    for extra in &ov.extra_entries {
        entries.push(json!({"argv": extra.argv, "label": extra.label}));
    }
    Ok(())
}

fn matches_argv_prefix(entry: &Value, prefix: &[String]) -> bool {
    let Some(arr) = entry.get("argv").and_then(Value::as_array) else {
        return false;
    };
    arr.len() >= prefix.len()
        && arr
            .iter()
            .zip(prefix.iter())
            .all(|(v, p)| v.as_str() == Some(p.as_str()))
}

fn validate_rules_with_hook(hook: &Path, rules_path: &Path) -> Result<()> {
    let mut cmd = Command::new(hook);
    cmd.arg("validate").arg(rules_path);
    let out = crate::transport::output_piped(&mut cmd, HOOK_TIMEOUT)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("tool-rule-hook validate failed: {}", stderr.trim()).into());
    }
    Ok(())
}

fn run_role_probes(
    spec: &BatchPrepareSpec,
    contract: Option<&ProjectContract>,
    role: &BatchRoleSpec,
    wt_path: &Path,
    rules_path: Option<&Path>,
) -> Result<()> {
    let (Some(hook), Some(rules), Some(profile)) = (
        spec.tool_rule_hook.as_deref(),
        rules_path,
        role.probe_profile.as_deref(),
    ) else {
        return Ok(());
    };
    let probes = select_probes(contract, profile)?;
    for probe in probes {
        run_one_probe(hook, rules, wt_path, probe)?;
    }
    Ok(())
}

fn select_probes<'a>(
    contract: Option<&'a ProjectContract>,
    profile: &str,
) -> Result<&'a [ProbeSpec]> {
    let Some(probes) = contract.and_then(|c| c.preflight_probes.as_ref()) else {
        return Ok(&[]);
    };
    match profile {
        "restricted" => Ok(&probes.restricted),
        "release" => Ok(&probes.release),
        other => Err(format!("unknown probe_profile: {other:?}").into()),
    }
}

fn run_one_probe(hook: &Path, rules_path: &Path, wt_path: &Path, probe: &ProbeSpec) -> Result<()> {
    let payload = serde_json::to_vec(&json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": probe.command},
        "cwd": wt_path,
        "session_id": "preflight",
    }))?;
    let mut cmd = Command::new(hook);
    cmd.arg("hook")
        .env("TOOL_RULE_HOOK_RULES", rules_path)
        .env_remove("TOOL_RULE_HOOK_VERIFY")
        .env_remove("TOOL_RULE_HOOK_CONTEXT");
    let out = crate::transport::output_piped_with_stdin(&mut cmd, &payload, HOOK_TIMEOUT)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "preflight probe {:?} hook exited {}: {}",
            probe.command,
            out.status,
            stderr.trim()
        )
        .into());
    }
    let actual = classify_hook_probe_output(&out.stdout, &probe.command)?;
    if actual != probe.expect {
        return Err(format!(
            "preflight probe {:?} expected {:?} but hook returned {:?}",
            probe.command, probe.expect, actual
        )
        .into());
    }
    Ok(())
}

fn classify_hook_probe_output(stdout: &[u8], command: &str) -> Result<ProbeExpect> {
    let val: Value = serde_json::from_slice(stdout)
        .map_err(|err| format!("preflight probe {command:?} produced invalid JSON: {err}"))?;
    if val == json!({}) {
        return Ok(ProbeExpect::Allow);
    }
    let hook_out = &val["hookSpecificOutput"];
    if hook_out["permissionDecision"].as_str() != Some("deny") {
        return Err(format!("preflight probe {command:?} returned unexpected JSON: {val}").into());
    }
    validate_probe_deny_reason(hook_out["permissionDecisionReason"].as_str(), command)?;
    Ok(ProbeExpect::Deny)
}

fn validate_probe_deny_reason(reason: Option<&str>, command: &str) -> Result<()> {
    let text = reason.ok_or_else(|| {
        format!("preflight probe {command:?} deny response missing permissionDecisionReason")
    })?;
    if text.contains("checker failure") || text.contains("unresolved") {
        return Err(format!(
            "preflight probe {command:?} failed closed with checker error: {text}"
        )
        .into());
    }
    Ok(())
}

pub(super) fn git_run(cwd: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args(args);
    let out = crate::transport::output_piped(&mut cmd, GIT_TIMEOUT)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {:?} failed: {}", args, stderr.trim()).into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
