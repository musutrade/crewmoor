//! Exact allow-list update for one guarded role, delegating validation to `tool-rule-hook`.
use super::{Team, context, launch_root, load, role_dir};
use crate::{
    Result,
    config::Config,
    feedback,
    record::Record,
    tool_policy::{self, Guard},
};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: crewmoor team allow-rule TEAM_DIR ROLE [--skip-source] -- ARGV...";

/// Add an exact `argv` exception to one role's `tool_guard.rules` via `tool-rule-hook rules-update`
/// and atomically refresh its active `session_store` snapshot (Codex or OpenCode) when bound.
pub fn allow_rule(dir: &Path, role: &str, argv: &[String], skip_source: bool) -> Result<Value> {
    validate_argv(argv)?;
    let team = load(dir)?;
    let (record, rules) = load_role_rules(&team, dir, role)?;
    let guard = record
        .config
        .tool_guard
        .as_ref()
        .ok_or("role has no tool_guard configured")?;
    apply_rules_update(&guard.checker, &rules, argv, skip_source)?;
    let revision = sync_session_store(&team, dir, role, &record.config, guard)?;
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

fn load_role_rules(team: &Team, dir: &Path, role: &str) -> Result<(Record, PathBuf)> {
    team.role(role)?;
    let record = Record::load(&launch_root(dir, role))?;
    let rules = record
        .config
        .tool_guard
        .as_ref()
        .ok_or("role has no tool_guard configured")?
        .rules
        .clone()
        .ok_or("role tool_guard has no rules file")?;
    Ok((record, rules))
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
    checker: &Path,
    rules: &Path,
    argv: &[String],
    skip_source: bool,
) -> Result<()> {
    let mut doc: Value = serde_json::from_slice(&fs::read(rules)?)?;
    patch_document(&mut doc, argv, skip_source)?;
    let bytes = serde_json::to_vec_pretty(&doc)?;
    let staged = write_staged_file(rules, &bytes)?;
    let result = tool_policy::update_rules_file(checker, rules, &staged);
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
    tool_policy::update_session(guard, config, &session)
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
