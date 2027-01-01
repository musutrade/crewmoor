//! Exact allow-list update for one guarded role, delegating validation to `tool-rule-hook`.
use super::{Team, context, launch_root, load, role_dir, status_checks};
use crate::{
    Result,
    config::Config,
    feedback,
    record::Record,
    tool_policy::{self, Guard},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const USAGE: &str = "usage: crewmoor team allow-rule TEAM_DIR ROLE [--skip-source] -- ARGV...";
const CHECKER_ENV: &str = "TOOL_RULE_HOOK_EXECUTABLE";
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Add an exact `argv` exception to one role's `tool_guard.rules` via `tool-rule-hook rules-update`
/// and atomically refresh its active `session_store` snapshot (Codex or OpenCode) when bound.
/// Requires `TOOL_RULE_HOOK_EXECUTABLE` to independently verify the role's configured checker.
pub fn allow_rule(dir: &Path, role: &str, argv: &[String], skip_source: bool) -> Result<Value> {
    let trusted = std::env::var_os(CHECKER_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    allow_rule_with_trusted_checker(dir, role, argv, skip_source, trusted.as_deref())
}

/// Variant with an explicit trusted `tool-rule-hook` anchor for deterministic testing/callers.
pub fn allow_rule_with_trusted_checker(
    dir: &Path,
    role: &str,
    argv: &[String],
    skip_source: bool,
    trusted_checker: Option<&Path>,
) -> Result<Value> {
    validate_argv(argv)?;
    let team = load(dir)?;
    team.role(role)?;
    let _role_lock = lock_role_dir(dir, role)?;
    apply_locked_allow_rule(&team, dir, role, argv, skip_source, trusted_checker)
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
    trusted_checker: Option<&Path>,
) -> Result<Value> {
    let (record, rules) = load_role_rules(team, dir, role)?;
    let guard = record
        .config
        .tool_guard
        .as_ref()
        .ok_or("role has no tool_guard configured")?;
    let checker = verify_trusted_checker(guard, trusted_checker)?;
    let _rules_lock = acquire_rules_lock(&rules)?;
    apply_rules_update(&checker, &rules, argv, skip_source)?;
    let revision = sync_session_store(&checker, team, dir, role, &record.config, guard)?;
    Ok(json!({
        "team_dir": dir,
        "role": role,
        "rules": rules,
        "argv": argv,
        "skip_source": skip_source,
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
    let (dir, role, skip_source, argv) = parse_args(args)?;
    allow_rule(Path::new(dir), role, argv, skip_source)
}

fn parse_args(args: &[String]) -> Result<(&str, &str, bool, &[String])> {
    let (dir, role, skip, argv) = match args {
        [dir, role, dash, argv @ ..] if dash == "--" => (dir, role, false, argv),
        [dir, role, flag, dash, argv @ ..] if flag == "--skip-source" && dash == "--" => {
            (dir, role, true, argv)
        }
        _ => return Err(USAGE.into()),
    };
    if argv.is_empty() {
        return Err(USAGE.into());
    }
    Ok((dir, role, skip, argv))
}

fn validate_argv(argv: &[String]) -> Result<()> {
    if argv.is_empty() || argv.iter().any(|item| item.is_empty()) {
        return Err("allow-rule requires at least one non-empty argv element".into());
    }
    Ok(())
}

fn apply_rules_update(
    checker: &File,
    rules: &Path,
    argv: &[String],
    skip_source: bool,
) -> Result<()> {
    let mut doc: Value = serde_json::from_slice(&fs::read(rules)?)?;
    patch_document(&mut doc, argv, skip_source)?;
    let bytes = serde_json::to_vec_pretty(&doc)?;
    let staged = write_staged_file(rules, &bytes)?;
    let result = tool_policy::update_rules_file_fd(checker, rules, &staged);
    let _ = fs::remove_file(&staged);
    result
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
    fn parse_args_handles_plain_skip_source_and_invalid_forms() {
        let plain = ["dir", "dev", "--", "cargo", "test", "--test", "team"].map(String::from);
        let (dir, role, skip, argv) = parse_args(&plain).unwrap();
        assert_eq!((dir, role, skip), ("dir", "dev", false));
        assert_eq!(argv, &["cargo", "test", "--test", "team"]);

        let skipped = [
            "dir",
            "dev",
            "--skip-source",
            "--",
            "python3",
            "scripts/check.py",
        ]
        .map(String::from);
        let (_, _, skip, argv) = parse_args(&skipped).unwrap();
        assert!(skip);
        assert_eq!(argv, &["python3", "scripts/check.py"]);

        for bad in [
            vec![],
            ["dir", "dev", "--"].map(String::from).into(),
            ["dir", "dev", "--skip-source", "--"]
                .map(String::from)
                .into(),
            ["dir", "dev", "cargo", "test"].map(String::from).into(),
        ] {
            assert!(parse_args(&bad).is_err());
        }
        assert!(validate_argv(&[]).is_err());
        assert!(validate_argv(&[String::new()]).is_err());
    }

    #[test]
    fn patch_document_appends_idempotently_and_rejects_bad_shapes() {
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

        let mut not_object = json!([]);
        assert!(patch_document(&mut not_object, &argv, false).is_err());
        let mut bad_allow = json!({"allow": "wrong"});
        assert!(patch_document(&mut bad_allow, &argv, false).is_err());
    }
}
