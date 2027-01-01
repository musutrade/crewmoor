//! Official versioned `.crewmoor/project.json` repository workflow contract
//! (`crewmoor project validate PATH [--json]`, Issue #145).
//!
//! Decouples repository quality gates, clean-env rules, restricted rule overrides,
//! preflight probes, and local release rules from any single orchestration platform.

use crate::Result;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

const USAGE: &str = "usage: crewmoor project validate PATH [--json]";
const MAX_CONTRACT_BYTES: u64 = 1_048_576;

/// Versioned `.crewmoor/project.json` contract (`schema_version = 1`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectContract {
    pub schema_version: u32,
    pub repo_slug: String,
    pub github_repo: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_lookup: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_env: Option<CleanEnvContract>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quality_redlines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incremental_crap: Option<GateSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub full_gates: Vec<GateSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_checks_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restricted_rules_overrides: Option<RestrictedRulesOverrides>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight_probes: Option<PreflightProbes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_merge: Option<PrMergeContract>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_release: Option<LocalReleaseContract>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CleanEnvContract {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prepend_path: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cargo_target_dir_strategy: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateSpec {
    pub name: String,
    #[serde(default)]
    pub clean_env: bool,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RestrictedRulesOverrides {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_argv_prefixes: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_entries: Vec<RuleOverrideEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuleOverrideEntry {
    pub argv: Vec<String>,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreflightProbes {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restricted: Vec<ProbeSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub release: Vec<ProbeSpec>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeExpect {
    Allow,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeSpec {
    pub command: String,
    pub expect: ProbeExpect,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrMergeContract {
    pub method: String,
    #[serde(default)]
    pub forbid_delete_branch_flag: bool,
    #[serde(default)]
    pub delete_remote_branch_separately: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalReleaseContract {
    pub enabled: bool,
    #[serde(default)]
    pub fast_forward_main: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub build_argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atomic_replace: Option<String>,
    #[serde(default)]
    pub verify_sha256_equal: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub never_touch: Vec<String>,
}

/// Summary emitted by `crewmoor project validate`.
#[derive(Clone, Debug, Serialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub path: String,
    pub schema_version: u32,
    pub repo_slug: String,
    pub github_repo: String,
    pub full_gate_count: usize,
    pub restricted_probe_count: usize,
    pub release_probe_count: usize,
}

/// CLI entrypoint for `crewmoor project validate PATH [--json]`.
pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    let path = parse_validate_args(args)?;
    let contract = load_and_validate(Path::new(path))?;
    let report = summarize_validation(path, &contract);
    let encoded = serde_json::to_string_pretty(&report)?;
    println!("{encoded}");
    Ok(())
}

fn parse_validate_args(args: &[String]) -> Result<&str> {
    let Some((cmd, rest)) = args.split_first() else {
        return Err(USAGE.into());
    };
    if cmd != "validate" {
        return Err(USAGE.into());
    }
    extract_validate_path(rest)
}

fn extract_validate_path(rest: &[String]) -> Result<&str> {
    match rest {
        [path] => Ok(path.as_str()),
        [a, b] if b == "--json" => Ok(a.as_str()),
        [a, b] if a == "--json" => Ok(b.as_str()),
        _ => Err(USAGE.into()),
    }
}

fn summarize_validation(path: &str, c: &ProjectContract) -> ValidationReport {
    let (res_probes, rel_probes) = match &c.preflight_probes {
        Some(p) => (p.restricted.len(), p.release.len()),
        None => (0, 0),
    };
    ValidationReport {
        valid: true,
        path: path.into(),
        schema_version: c.schema_version,
        repo_slug: c.repo_slug.clone(),
        github_repo: c.github_repo.clone(),
        full_gate_count: c.full_gates.len(),
        restricted_probe_count: res_probes,
        release_probe_count: rel_probes,
    }
}

/// Reads a `.crewmoor/project.json` file (FIFO/symlink safe, bounded) and validates its schema.
pub fn load_and_validate(path: &Path) -> Result<ProjectContract> {
    let file = crate::message::verify_handoff::open_regular_nofollow(path)?;
    let bytes = crate::fs_util::read_bounded(file, MAX_CONTRACT_BYTES, "project contract")?;
    let contract: ProjectContract = serde_json::from_slice(&bytes)?;
    contract.validate()?;
    Ok(contract)
}

impl ProjectContract {
    /// Performs deterministic structural and placeholder hygiene validation.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 {
            return Err(format!(
                "unsupported project contract schema_version {} (expected 1)",
                self.schema_version
            )
            .into());
        }
        validate_slug(&self.repo_slug)?;
        validate_github_repo(&self.github_repo)?;
        validate_clean_env(self.clean_env.as_ref())?;
        validate_gates(self.incremental_crap.as_ref(), &self.full_gates)?;
        validate_overrides(self.restricted_rules_overrides.as_ref())?;
        validate_probes(self.preflight_probes.as_ref())?;
        validate_release(self.local_release.as_ref())
    }
}

/// Deterministically renders `{{KEY}}` placeholders and fails closed if any `{{...}}` remains.
pub fn render_placeholders(template: &str, vars: &BTreeMap<&str, &str>) -> Result<String> {
    let mut rendered = template.to_owned();
    for (key, val) in vars {
        let token = format!("{{{{{key}}}}}");
        rendered = rendered.replace(&token, val);
    }
    if has_unresolved_mustache(&rendered) {
        return Err("unresolved {{...}} placeholder remaining after template rendering".into());
    }
    Ok(rendered)
}

pub(crate) fn has_unresolved_mustache(text: &str) -> bool {
    let Some(start) = text.find("{{") else {
        return false;
    };
    text[start + 2..].contains("}}")
}

fn validate_slug(slug: &str) -> Result<()> {
    let ok = !slug.is_empty()
        && slug.len() <= 128
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !ok || slug.contains("..") {
        return Err(format!("invalid project repo_slug: {slug:?}").into());
    }
    Ok(())
}

fn validate_github_repo(repo: &str) -> Result<()> {
    let Some((owner, name)) = repo.split_once('/') else {
        return Err(format!("github_repo must be owner/repo: {repo:?}").into());
    };
    if owner.is_empty()
        || name.is_empty()
        || name.contains('/')
        || repo.chars().any(char::is_whitespace)
    {
        return Err(format!("invalid github_repo: {repo:?}").into());
    }
    Ok(())
}

fn validate_clean_env(env: Option<&CleanEnvContract>) -> Result<()> {
    let Some(env) = env else {
        return Ok(());
    };
    for name in &env.unset {
        if !is_valid_env_name(name) {
            return Err(format!("invalid clean_env.unset variable name: {name:?}").into());
        }
    }
    for item in &env.prepend_path {
        validate_no_mustache(item, "clean_env.prepend_path")?;
    }
    Ok(())
}

fn is_valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn validate_gates(inc: Option<&GateSpec>, full: &[GateSpec]) -> Result<()> {
    if let Some(gate) = inc {
        validate_one_gate(gate)?;
    }
    for gate in full {
        validate_one_gate(gate)?;
    }
    Ok(())
}

fn validate_one_gate(gate: &GateSpec) -> Result<()> {
    if gate.name.trim().is_empty() || gate.command.trim().is_empty() {
        return Err("project gate requires non-empty name and command".into());
    }
    validate_no_mustache(&gate.command, &gate.name)
}

fn validate_overrides(ov: Option<&RestrictedRulesOverrides>) -> Result<()> {
    let Some(ov) = ov else {
        return Ok(());
    };
    for prefix in &ov.remove_argv_prefixes {
        validate_argv_slice(prefix, "remove_argv_prefixes")?;
    }
    for entry in &ov.extra_entries {
        validate_argv_slice(&entry.argv, "extra_entries[].argv")?;
        if entry.label.trim().is_empty() {
            return Err(
                "restricted_rules_overrides.extra_entries[].label must be non-empty".into(),
            );
        }
    }
    Ok(())
}

fn validate_argv_slice(argv: &[String], label: &str) -> Result<()> {
    if argv.is_empty() || argv.iter().any(|s| s.is_empty()) {
        return Err(format!("{label} must contain non-empty elements").into());
    }
    for item in argv {
        validate_no_mustache(item, label)?;
    }
    Ok(())
}

fn validate_probes(probes: Option<&PreflightProbes>) -> Result<()> {
    let Some(probes) = probes else {
        return Ok(());
    };
    for probe in probes.restricted.iter().chain(probes.release.iter()) {
        if probe.command.trim().is_empty() {
            return Err("preflight probe command must be non-empty".into());
        }
        validate_no_mustache(&probe.command, "preflight_probes")?;
    }
    Ok(())
}

fn validate_release(rel: Option<&LocalReleaseContract>) -> Result<()> {
    let Some(rel) = rel else {
        return Ok(());
    };
    if !rel.enabled {
        return Ok(());
    }
    validate_argv_slice(&rel.build_argv, "local_release.build_argv")?;
    if rel.install_targets.is_empty() {
        return Err("local_release.install_targets must be non-empty when enabled".into());
    }
    if let Some(mode) = &rel.file_mode {
        validate_octal_mode(mode)?;
    }
    Ok(())
}

fn validate_octal_mode(mode: &str) -> Result<()> {
    let ok = (3..=4).contains(&mode.len()) && mode.bytes().all(|b| (b'0'..=b'7').contains(&b));
    if !ok {
        return Err(format!("invalid local_release.file_mode: {mode:?}").into());
    }
    Ok(())
}

fn validate_no_mustache(text: &str, label: &str) -> Result<()> {
    if has_unresolved_mustache(text) {
        return Err(format!("unresolved placeholder in {label}: {text:?}").into());
    }
    Ok(())
}
