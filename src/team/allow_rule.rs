//! Exact, scoped, and auditable allow-list updates for one guarded role, delegating
//! validation to `tool-rule-hook` with audit logging and automatic expiry/rotation convergence.
use super::{Team, context, launch_root, load, role_dir, status_checks};
use crate::{
    Result,
    config::Config,
    feedback,
    record::Record,
    tool_policy::{self, Guard},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const USAGE: &str = "usage: crewmoor team allow-rule TEAM_DIR ROLE [--skip-source] [--reason TEXT] [--for-message ID] [--expires EPOCH_SECS] [--until-rotate] -- ARGV...";
const CHECKER_ENV: &str = "TOOL_RULE_HOOK_EXECUTABLE";
const LOCK_WAIT: Duration = Duration::from_secs(5);
pub(super) const AUDIT_LOG_FILE: &str = "allow-rules.audit.jsonl";
pub(super) const SCOPED_REGISTRY_FILE: &str = "allow-rules.scoped.json";

/// Optional scoping and audit metadata attached to an `allow-rule` grant.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct AllowRuleScope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_epoch_s: Option<u64>,
    #[serde(default, skip_serializing_if = "crate::config::is_false")]
    pub until_rotate: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct ScopedAllowEntry {
    argv: Vec<String>,
    skip_source: bool,
    granted_epoch_s: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    for_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_epoch_s: Option<u64>,
    #[serde(default)]
    until_rotate: bool,
}

#[derive(Clone, Debug, Serialize)]
struct AllowAuditRecord<'a> {
    recorded_epoch_s: u64,
    action: &'static str,
    team: &'a str,
    role: &'a str,
    argv: &'a [String],
    skip_source: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    for_message: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_epoch_s: Option<u64>,
    until_rotate: bool,
}

/// Add an exact `argv` exception to one role's `tool_guard.rules` via `tool-rule-hook rules-update`
/// and atomically refresh its active `session_store` snapshot (Codex or OpenCode) when bound.
/// Requires `TOOL_RULE_HOOK_EXECUTABLE` to independently verify the role's configured checker.
pub fn allow_rule(dir: &Path, role: &str, argv: &[String], skip_source: bool) -> Result<Value> {
    allow_rule_scoped_with_trusted_checker(
        dir,
        role,
        argv,
        skip_source,
        &AllowRuleScope::default(),
        env_trusted_checker().as_deref(),
    )
}

/// Variant with an explicit trusted `tool-rule-hook` anchor for deterministic testing/callers.
pub fn allow_rule_with_trusted_checker(
    dir: &Path,
    role: &str,
    argv: &[String],
    skip_source: bool,
    trusted_checker: Option<&Path>,
) -> Result<Value> {
    allow_rule_scoped_with_trusted_checker(
        dir,
        role,
        argv,
        skip_source,
        &AllowRuleScope::default(),
        trusted_checker,
    )
}

/// Full scoped & auditable `allow-rule` API with explicit trusted `tool-rule-hook` anchor.
pub fn allow_rule_scoped_with_trusted_checker(
    dir: &Path,
    role: &str,
    argv: &[String],
    skip_source: bool,
    scope: &AllowRuleScope,
    trusted_checker: Option<&Path>,
) -> Result<Value> {
    validate_argv(argv)?;
    validate_scope(scope)?;
    let team = load(dir)?;
    team.role(role)?;
    let _role_lock = lock_role_dir(dir, role)?;
    apply_locked_allow_rule(&team, dir, role, argv, skip_source, scope, trusted_checker)
}

/// Removes any expired scoped entries (`expires_epoch_s <= now_epoch_s`) from the role's rules
/// file, refreshes its active `session_store`, and records `"expire"` entries in the audit log.
pub fn prune_expired_allow_rules(
    dir: &Path,
    role: &str,
    now_epoch_s: u64,
    trusted_checker: Option<&Path>,
) -> Result<usize> {
    let team = load(dir)?;
    team.role(role)?;
    let _role_lock = lock_role_dir(dir, role)?;
    prune_locked_role(&team, dir, role, now_epoch_s, trusted_checker)
}

fn prune_locked_role(
    team: &Team,
    dir: &Path,
    role: &str,
    now_epoch_s: u64,
    trusted_checker: Option<&Path>,
) -> Result<usize> {
    let (record, rules, guard, checker) = load_trusted_guard(team, dir, role, trusted_checker)?;
    let _rules_lock = acquire_rules_lock(&rules)?;
    let pruned = prune_scoped_entries_locked(
        &team.team,
        role,
        &role_dir(dir, role),
        &rules,
        Some(&checker),
        now_epoch_s,
        false,
    )?;
    if pruned > 0 {
        let _ = sync_session_store(&checker, team, dir, role, &record.config, &guard)?;
    }
    Ok(pruned)
}

fn load_trusted_guard(
    team: &Team,
    dir: &Path,
    role: &str,
    trusted_checker: Option<&Path>,
) -> Result<(Record, PathBuf, Guard, File)> {
    let (record, rules) = load_role_rules(team, dir, role)?;
    let guard = record
        .config
        .tool_guard
        .clone()
        .ok_or("role has no tool_guard configured")?;
    let checker = verify_trusted_checker(&guard, trusted_checker)?;
    Ok((record, rules, guard, checker))
}

/// Called by `team rotate` after archiving the previous generation: strips all `until_rotate`
/// and expired entries from the role's shared rules file so temporary grants never leak across
/// worker rotations, and carries forward unexpired non-`until_rotate` entries to the active role.
pub(super) fn converge_on_rotate(
    dir: &Path,
    team: &Team,
    role: &str,
    archive_dir: &Path,
) -> Result<usize> {
    let entries = load_scoped_entries(archive_dir)?;
    if entries.is_empty() {
        return Ok(0);
    }
    let spec = team.role(role)?;
    let Some(policy) = &spec.tool_policy else {
        return Ok(0);
    };
    let resolved = policy.resolve(&spec.cwd);
    if !resolved.rules.is_file() {
        return Ok(0);
    }
    let trusted = env_trusted_checker();
    let checker = status_checks::open_verified_checker(&resolved.checker, trusted.as_deref());
    let _rules_lock = acquire_rules_lock(&resolved.rules)?;
    let now = now_epoch_secs()?;
    apply_rotate_convergence(
        &RotateTarget {
            team: &team.team,
            role,
            active_role_dir: &role_dir(dir, role),
            archive_dir,
            rules: &resolved.rules,
            checker: checker.as_ref(),
        },
        entries,
        now,
    )
}

struct RotateTarget<'a> {
    team: &'a str,
    role: &'a str,
    active_role_dir: &'a Path,
    archive_dir: &'a Path,
    rules: &'a Path,
    checker: Option<&'a File>,
}

fn apply_rotate_convergence(
    target: &RotateTarget<'_>,
    entries: Vec<ScopedAllowEntry>,
    now: u64,
) -> Result<usize> {
    let (removed, kept): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|e| should_converge_entry(e, now, true));
    if !removed.is_empty() {
        strip_entries_from_rules(target.rules, target.checker, &removed)?;
        log_converged_entries(
            target.team,
            target.role,
            target.archive_dir,
            &removed,
            now,
            true,
        )?;
    }
    if !kept.is_empty() {
        save_kept_scoped_entries(target.active_role_dir, &kept)?;
    }
    Ok(removed.len())
}

fn env_trusted_checker() -> Option<PathBuf> {
    std::env::var_os(CHECKER_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn lock_role_dir(dir: &Path, role: &str) -> Result<crate::record::Lock> {
    let role_root = role_dir(dir, role);
    if !role_root.is_dir() {
        return Err(format!("role {role} has not been launched").into());
    }
    crate::record::Lock::acquire(&role_root, LOCK_WAIT)
}

fn apply_locked_allow_rule(
    team: &Team,
    dir: &Path,
    role: &str,
    argv: &[String],
    skip_source: bool,
    scope: &AllowRuleScope,
    trusted_checker: Option<&Path>,
) -> Result<Value> {
    let (record, rules, guard, checker) = load_trusted_guard(team, dir, role, trusted_checker)?;
    let _rules_lock = acquire_rules_lock(&rules)?;
    let now = now_epoch_secs()?;
    reject_past_expiry(scope, now)?;
    let role_root = role_dir(dir, role);
    let _ = prune_scoped_entries_locked(
        &team.team,
        role,
        &role_root,
        &rules,
        Some(&checker),
        now,
        false,
    )?;
    apply_rules_update(&checker, &rules, argv, skip_source)?;
    record_grant_audit(&team.team, role, &role_root, argv, skip_source, scope, now)?;
    let revision = sync_session_store(&checker, team, dir, role, &record.config, &guard)?;
    Ok(json!({
        "team_dir": dir,
        "role": role,
        "rules": rules,
        "argv": argv,
        "skip_source": skip_source,
        "scope": scope,
        "audit_log": role_root.join(AUDIT_LOG_FILE),
        "session_updated": revision.is_some(),
        "revision": revision,
    }))
}

fn verify_trusted_checker(guard: &Guard, trusted_checker: Option<&Path>) -> Result<File> {
    status_checks::open_verified_checker(&guard.checker, trusted_checker).ok_or_else(|| {
        format!(
            "role tool-rule-hook checker is not independently trusted via {CHECKER_ENV}; refusing execution"
        )
        .into()
    })
}

fn load_role_rules(team: &Team, dir: &Path, role: &str) -> Result<(Record, PathBuf)> {
    let spec = team.role(role)?;
    let record = Record::load(&launch_root(dir, role))?;
    let guard = record
        .config
        .tool_guard
        .as_ref()
        .ok_or("role has no tool_guard configured")?;
    let rules = guard
        .rules
        .clone()
        .ok_or("role tool_guard has no rules file")?;
    verify_policy_matches_record(spec, guard, &rules)?;
    Ok((record, rules))
}

fn verify_policy_matches_record(spec: &super::Role, guard: &Guard, rules: &Path) -> Result<()> {
    let Some(policy) = &spec.tool_policy else {
        return Ok(());
    };
    let resolved = policy.resolve(&spec.cwd);
    if resolved.checker != guard.checker || resolved.rules != rules {
        return Err(
            "launch record tool_guard checker/rules disagrees with team.json; refusing allow-rule"
                .into(),
        );
    }
    Ok(())
}

fn acquire_rules_lock(rules: &Path) -> Result<File> {
    let lock_path = rules_lock_path(rules)?;
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)?;
    lock_file_with_retry(&file, LOCK_WAIT)?;
    Ok(file)
}

fn rules_lock_path(rules: &Path) -> Result<PathBuf> {
    let parent = rules.parent().ok_or("rules file has no parent directory")?;
    let name = rules
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("rules file name must be UTF-8")?;
    Ok(parent.join(format!(".{name}.lock")))
}

fn lock_file_with_retry(file: &File, wait: Duration) -> Result<()> {
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => return Err(format!("rules file is locked: {error}").into()),
        }
    }
}

pub(super) fn cli(args: &[String]) -> Result<Value> {
    let parsed = parse_args(args)?;
    allow_rule_scoped_with_trusted_checker(
        Path::new(parsed.dir),
        parsed.role,
        parsed.argv,
        parsed.skip_source,
        &parsed.scope,
        env_trusted_checker().as_deref(),
    )
}

struct ParsedAllowArgs<'a> {
    dir: &'a str,
    role: &'a str,
    skip_source: bool,
    scope: AllowRuleScope,
    argv: &'a [String],
}

fn parse_args(args: &[String]) -> Result<ParsedAllowArgs<'_>> {
    if args.len() < 4 {
        return Err(USAGE.into());
    }
    let dir = args[0].as_str();
    let role = args[1].as_str();
    let Some(dash_pos) = args[2..].iter().position(|a| a == "--").map(|p| p + 2) else {
        return Err(USAGE.into());
    };
    let argv = &args[dash_pos + 1..];
    if argv.is_empty() {
        return Err(USAGE.into());
    }
    let (skip_source, scope) = parse_scope_flags(&args[2..dash_pos])?;
    Ok(ParsedAllowArgs {
        dir,
        role,
        skip_source,
        scope,
        argv,
    })
}

fn parse_scope_flags(flags: &[String]) -> Result<(bool, AllowRuleScope)> {
    let mut skip_source = false;
    let mut scope = AllowRuleScope::default();
    let mut i = 0usize;
    while i < flags.len() {
        i += consume_scope_flag(flags, i, &mut skip_source, &mut scope)?;
    }
    Ok((skip_source, scope))
}

fn consume_scope_flag(
    flags: &[String],
    i: usize,
    skip_source: &mut bool,
    scope: &mut AllowRuleScope,
) -> Result<usize> {
    match flags[i].as_str() {
        "--skip-source" => {
            *skip_source = true;
            Ok(1)
        }
        "--until-rotate" => {
            scope.until_rotate = true;
            Ok(1)
        }
        flag => consume_scope_value_flag(flags, i, flag, scope),
    }
}

fn consume_scope_value_flag(
    flags: &[String],
    i: usize,
    flag: &str,
    scope: &mut AllowRuleScope,
) -> Result<usize> {
    let val = flags
        .get(i + 1)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    match flag {
        "--reason" => scope.reason = Some(val.clone()),
        "--for-message" => scope.for_message = Some(val.clone()),
        "--expires" => {
            let epoch: u64 = val
                .parse()
                .map_err(|_| format!("invalid --expires epoch seconds: {val:?}"))?;
            scope.expires_epoch_s = Some(epoch);
        }
        other => return Err(format!("unknown allow-rule option: {other}").into()),
    }
    Ok(2)
}

fn validate_argv(argv: &[String]) -> Result<()> {
    if argv.is_empty() || argv.iter().any(|item| item.is_empty()) {
        return Err("allow-rule requires at least one non-empty argv element".into());
    }
    Ok(())
}

fn validate_scope(scope: &AllowRuleScope) -> Result<()> {
    if let Some(reason) = &scope.reason
        && (reason.trim().is_empty() || reason.len() > 512 || reason.chars().any(char::is_control))
    {
        return Err("allow-rule --reason must be 1..=512 non-control bytes".into());
    }
    if let Some(msg_id) = &scope.for_message {
        crate::feedback::model::identifier(msg_id)?;
    }
    Ok(())
}

fn reject_past_expiry(scope: &AllowRuleScope, now_epoch_s: u64) -> Result<()> {
    if let Some(exp) = scope.expires_epoch_s
        && exp <= now_epoch_s
    {
        return Err(format!(
            "allow-rule --expires {exp} must be in the future (now={now_epoch_s})"
        )
        .into());
    }
    Ok(())
}

fn read_regular_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    label: &'static str,
) -> Result<T> {
    let file = crate::message::verify_handoff::open_regular_nofollow(path)?;
    let bytes = crate::fs_util::read_bounded(file, 1_048_576, label)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn apply_rules_update(
    checker: &File,
    rules: &Path,
    argv: &[String],
    skip_source: bool,
) -> Result<()> {
    let mut doc: Value = read_regular_json(rules, "tool-rule-hook rules")?;
    patch_document(&mut doc, argv, skip_source)?;
    write_rules_via_checker(Some(checker), rules, &doc)
}

fn write_rules_via_checker(checker: Option<&File>, rules: &Path, doc: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(doc)?;
    if let Some(checker_fd) = checker {
        let staged = write_staged_file(rules, &bytes)?;
        let result = tool_policy::update_rules_file_fd(checker_fd, rules, &staged);
        let _ = fs::remove_file(&staged);
        return result;
    }
    let parent = rules.parent().ok_or("rules file has no parent directory")?;
    let name = rules
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("rules file name must be UTF-8")?;
    crate::fs_util::replace_atomic(parent, name, &bytes, false)
}

fn patch_document(doc: &mut Value, argv: &[String], skip_source: bool) -> Result<()> {
    let object = doc
        .as_object_mut()
        .ok_or("rules file must be a JSON object")?;
    append_unique(object, "allow", argv)?;
    if skip_source {
        append_unique(object, "skip_source", argv)?;
    }
    Ok(())
}

fn remove_from_document(doc: &mut Value, argv: &[String], skip_source: bool) -> Result<()> {
    let object = doc
        .as_object_mut()
        .ok_or("rules file must be a JSON object")?;
    remove_entry(object, "allow", argv);
    if skip_source {
        remove_entry(object, "skip_source", argv);
    }
    Ok(())
}

fn remove_entry(object: &mut serde_json::Map<String, Value>, field: &str, argv: &[String]) {
    let target = json!(argv);
    if let Some(list) = object.get_mut(field).and_then(Value::as_array_mut) {
        list.retain(|item| item != &target);
    }
}

fn append_unique(
    object: &mut serde_json::Map<String, Value>,
    field: &str,
    argv: &[String],
) -> Result<()> {
    let list = object
        .entry(field)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| format!("rules field {field} must be a JSON array"))?;
    let entry = json!(argv);
    if !list.contains(&entry) {
        list.push(entry);
    }
    Ok(())
}

fn record_grant_audit(
    team: &str,
    role: &str,
    role_root: &Path,
    argv: &[String],
    skip_source: bool,
    scope: &AllowRuleScope,
    now_epoch_s: u64,
) -> Result<()> {
    let rec = AllowAuditRecord {
        recorded_epoch_s: now_epoch_s,
        action: "grant",
        team,
        role,
        argv,
        skip_source,
        reason: scope.reason.as_deref(),
        for_message: scope.for_message.as_deref(),
        expires_epoch_s: scope.expires_epoch_s,
        until_rotate: scope.until_rotate,
    };
    append_audit_record(&role_root.join(AUDIT_LOG_FILE), &rec)?;
    if scope.expires_epoch_s.is_some() || scope.until_rotate {
        save_scoped_entry(role_root, argv, skip_source, scope, now_epoch_s)?;
    } else {
        drop_scoped_entry(role_root, argv)?;
    }
    Ok(())
}

fn drop_scoped_entry(role_root: &Path, argv: &[String]) -> Result<()> {
    let mut entries = load_scoped_entries(role_root)?;
    let before = entries.len();
    entries.retain(|e| e.argv != argv);
    if entries.len() != before {
        save_kept_scoped_entries(role_root, &entries)?;
    }
    Ok(())
}

fn save_scoped_entry(
    role_root: &Path,
    argv: &[String],
    skip_source: bool,
    scope: &AllowRuleScope,
    now_epoch_s: u64,
) -> Result<()> {
    let mut entries = load_scoped_entries(role_root)?;
    entries.retain(|e| e.argv != argv);
    entries.push(ScopedAllowEntry {
        argv: argv.to_vec(),
        skip_source,
        granted_epoch_s: now_epoch_s,
        reason: scope.reason.clone(),
        for_message: scope.for_message.clone(),
        expires_epoch_s: scope.expires_epoch_s,
        until_rotate: scope.until_rotate,
    });
    let bytes = serde_json::to_vec_pretty(&entries)?;
    crate::fs_util::replace_atomic(role_root, SCOPED_REGISTRY_FILE, &bytes, false)
}

fn load_scoped_entries(dir: &Path) -> Result<Vec<ScopedAllowEntry>> {
    let path = dir.join(SCOPED_REGISTRY_FILE);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err.into()),
        Ok(_) => read_regular_json(&path, "scoped allow-rules"),
    }
}

fn prune_scoped_entries_locked(
    team: &str,
    role: &str,
    state_dir: &Path,
    rules: &Path,
    checker: Option<&File>,
    now_epoch_s: u64,
    is_rotate: bool,
) -> Result<usize> {
    let entries = load_scoped_entries(state_dir)?;
    let (removed, kept): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|e| should_converge_entry(e, now_epoch_s, is_rotate));
    if removed.is_empty() {
        return Ok(0);
    }
    strip_entries_from_rules(rules, checker, &removed)?;
    save_kept_scoped_entries(state_dir, &kept)?;
    log_converged_entries(team, role, state_dir, &removed, now_epoch_s, is_rotate)?;
    Ok(removed.len())
}

fn strip_entries_from_rules(
    rules: &Path,
    checker: Option<&File>,
    removed: &[ScopedAllowEntry],
) -> Result<()> {
    let mut doc: Value = read_regular_json(rules, "tool-rule-hook rules")?;
    for entry in removed {
        remove_from_document(&mut doc, &entry.argv, entry.skip_source)?;
    }
    write_rules_via_checker(checker, rules, &doc)
}

fn save_kept_scoped_entries(state_dir: &Path, kept: &[ScopedAllowEntry]) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(kept)?;
    crate::fs_util::replace_atomic(state_dir, SCOPED_REGISTRY_FILE, &bytes, false)
}

fn should_converge_entry(entry: &ScopedAllowEntry, now_epoch_s: u64, is_rotate: bool) -> bool {
    let expired = entry.expires_epoch_s.is_some_and(|exp| exp <= now_epoch_s);
    expired || (is_rotate && entry.until_rotate)
}

fn log_converged_entries(
    team: &str,
    role: &str,
    state_dir: &Path,
    removed: &[ScopedAllowEntry],
    now_epoch_s: u64,
    is_rotate: bool,
) -> Result<()> {
    let action = if is_rotate {
        "rotate_converge"
    } else {
        "expire"
    };
    let audit_path = state_dir.join(AUDIT_LOG_FILE);
    for entry in removed {
        let rec = AllowAuditRecord {
            recorded_epoch_s: now_epoch_s,
            action,
            team,
            role,
            argv: &entry.argv,
            skip_source: entry.skip_source,
            reason: entry.reason.as_deref(),
            for_message: entry.for_message.as_deref(),
            expires_epoch_s: entry.expires_epoch_s,
            until_rotate: entry.until_rotate,
        };
        append_audit_record(&audit_path, &rec)?;
    }
    Ok(())
}

fn append_audit_record(path: &Path, rec: &AllowAuditRecord<'_>) -> Result<()> {
    let mut line = serde_json::to_vec(rec)?;
    line.push(b'\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(&line)?;
    Ok(())
}

fn now_epoch_secs() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn write_staged_file(rules: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let parent = rules.parent().ok_or("rules file has no parent directory")?;
    let staged = parent.join(format!(
        ".rules-update.{}.json",
        uuid::Uuid::new_v4().simple()
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&staged)?;
    if let Err(error) = file.write_all(bytes) {
        let _ = fs::remove_file(&staged);
        return Err(error.into());
    }
    Ok(staged)
}

fn sync_session_store(
    checker: &File,
    team: &Team,
    dir: &Path,
    role: &str,
    config: &Config,
    guard: &Guard,
) -> Result<Option<u64>> {
    if guard.session_store.is_none() {
        return Ok(None);
    }
    if !role_dir(dir, role).join("context.json").exists() {
        return Ok(None);
    }
    let ctx = context(dir, role)?;
    let Some(session) = feedback::registered_session(&team.feedback_registry, &ctx)? else {
        return Ok(None);
    };
    tool_policy::update_session_fd(checker, guard, config, &session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_handles_plain_skip_source_scoped_and_invalid_forms() {
        let plain = ["dir", "dev", "--", "cargo", "test", "--test", "team"].map(String::from);
        let p = parse_args(&plain).unwrap();
        assert_eq!((p.dir, p.role, p.skip_source), ("dir", "dev", false));
        assert_eq!(p.argv, &["cargo", "test", "--test", "team"]);

        let scoped = [
            "dir",
            "dev",
            "--skip-source",
            "--reason",
            "run targeted test",
            "--for-message",
            "msg-42",
            "--expires",
            "1893456000",
            "--until-rotate",
            "--",
            "python3",
            "scripts/check.py",
        ]
        .map(String::from);
        let s = parse_args(&scoped).unwrap();
        assert!(s.skip_source);
        assert_eq!(s.scope.reason.as_deref(), Some("run targeted test"));
        assert_eq!(s.scope.for_message.as_deref(), Some("msg-42"));
        assert_eq!(s.scope.expires_epoch_s, Some(1_893_456_000));
        assert!(s.scope.until_rotate);
        assert_eq!(s.argv, &["python3", "scripts/check.py"]);

        for bad in [
            vec![],
            ["dir", "dev", "--"].map(String::from).into(),
            ["dir", "dev", "--skip-source", "--"]
                .map(String::from)
                .into(),
            ["dir", "dev", "cargo", "test"].map(String::from).into(),
            ["dir", "dev", "--expires", "nope", "--", "cargo"]
                .map(String::from)
                .into(),
            ["dir", "dev", "--unknown", "--", "cargo"]
                .map(String::from)
                .into(),
        ] {
            assert!(parse_args(&bad).is_err());
        }
        assert!(validate_argv(&[]).is_err());
        assert!(validate_argv(&[String::new()]).is_err());
    }

    #[test]
    fn patch_document_appends_idempotently_removes_and_rejects_bad_shapes() {
        let mut doc = json!({"entries": []});
        let argv = ["cargo", "test", "--test", "team"].map(String::from);
        patch_document(&mut doc, &argv, false).unwrap();
        patch_document(&mut doc, &argv, false).unwrap();
        assert_eq!(doc["allow"], json!([["cargo", "test", "--test", "team"]]));
        assert!(doc.get("skip_source").is_none());

        patch_document(&mut doc, &argv, true).unwrap();
        patch_document(&mut doc, &argv, true).unwrap();
        assert_eq!(
            doc["skip_source"],
            json!([["cargo", "test", "--test", "team"]])
        );

        remove_from_document(&mut doc, &argv, true).unwrap();
        assert_eq!(doc["allow"], json!([]));
        assert_eq!(doc["skip_source"], json!([]));

        let mut not_object = json!([]);
        assert!(patch_document(&mut not_object, &argv, false).is_err());
        let mut bad_allow = json!({"allow": "wrong"});
        assert!(patch_document(&mut bad_allow, &argv, false).is_err());
    }
}
