//! Controller-side session store and rules-update protocol calls to `tool-rule-hook`.
use super::{Guard, hook};
use crate::{
    Result,
    config::{AgentKind, Config},
    feedback,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[derive(Debug, Deserialize)]
pub(crate) struct SessionState {
    pub revision: u64,
    pub ended: bool,
    pub rules: Option<PathBuf>,
    #[serde(default)]
    pub directory: Option<PathBuf>,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    pub verifier: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    pub policy: Option<Value>,
}

/// Preserve explicit JSON `null` as `Some(Value::Null)` while omitted fields stay `None`.
fn deserialize_present_value<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

/// Bind a Codex session in `tool-rule-hook`'s plugin store before the first business message.
/// Idempotently reuses an active binding with identical directory/rules/verifier/policy;
/// handles concurrent `team bind` races and rejects ended or mismatched bindings.
pub(crate) fn bind_codex(guard: &Guard, config: &Config, session: &str) -> Result<()> {
    if !guard.codex_uses_store(&config.agent) {
        return Ok(());
    }
    if let Some(existing) = show(guard, "codex-session-show", session, session)? {
        return check_existing_codex(&existing, guard, config);
    }
    finish_codex_bind(
        guard,
        config,
        session,
        send_codex_bind(guard, config, session),
    )
}

fn finish_codex_bind(
    guard: &Guard,
    config: &Config,
    session: &str,
    outcome: Result<()>,
) -> Result<()> {
    let Err(error) = outcome else {
        return Ok(());
    };
    if !is_already_bound_race(error.as_ref()) {
        return Err(error);
    }
    verify_raced_codex_bind(guard, config, session, error)
}

fn verify_raced_codex_bind(
    guard: &Guard,
    config: &Config,
    session: &str,
    error: Box<dyn std::error::Error>,
) -> Result<()> {
    let existing = show(guard, "codex-session-show", session, session)?.ok_or(error)?;
    check_existing_codex(&existing, guard, config)
}

fn is_already_bound_race(error: &(dyn std::error::Error + 'static)) -> bool {
    error.to_string().contains("session already bound")
}

fn send_codex_bind(guard: &Guard, config: &Config, session: &str) -> Result<()> {
    let store = guard
        .session_store
        .as_ref()
        .ok_or("session store missing")?;
    let request = session_request(guard, config, session, session, None)?;
    let mut command = Command::new(&guard.checker);
    command.arg("codex-session-bind").arg(store);
    let result = hook::forward(command, &request)?;
    if result["revision"] != 1 {
        return Err("Codex session store binding was not confirmed; do not retry".into());
    }
    Ok(())
}

/// Close an active Codex or OpenCode session store binding with a tombstone;
/// unbound or ended is idempotent.
pub(crate) fn end_session(guard: &Guard, agent: &AgentKind, session: &str) -> Result<()> {
    let Some((show_mode, end_mode, scope)) = end_modes(guard, agent, session)? else {
        return Ok(());
    };
    let Some(store) = &guard.session_store else {
        return Ok(());
    };
    let Some(state) = show(guard, show_mode, scope, session)? else {
        return Ok(());
    };
    if state.ended {
        return Ok(());
    }
    send_session_end(guard, end_mode, store, scope, session, state.revision)
}

fn end_modes<'a>(
    guard: &'a Guard,
    agent: &AgentKind,
    session: &'a str,
) -> Result<Option<(&'static str, &'static str, &'a str)>> {
    if guard.session_store.is_none() {
        return Ok(None);
    }
    match agent {
        AgentKind::Codex => Ok(Some(("codex-session-show", "codex-session-end", session))),
        AgentKind::OpenCode => {
            let scope = guard
                .session_scope
                .as_deref()
                .ok_or("OpenCode session scope missing")?;
            Ok(Some(("session-show", "session-end", scope)))
        }
        AgentKind::Claude | AgentKind::Antigravity => Ok(None),
    }
}

fn send_session_end(
    guard: &Guard,
    end_mode: &str,
    store: &Path,
    scope: &str,
    session: &str,
    revision: u64,
) -> Result<()> {
    let mut command = Command::new(&guard.checker);
    command.arg(end_mode).arg(store);
    let request = json!({
        "scope": scope,
        "session": session,
        "expected_revision": revision,
    });
    let result = hook::forward(command, &request)?;
    if result["ended"] != true {
        return Err(format!("session store {end_mode} was not confirmed").into());
    }
    Ok(())
}

/// Atomically refresh an active Codex or OpenCode session store snapshot via an already-verified
/// open checker file descriptor (`/proc/self/fd/<fd>`), using CAS revision.
pub(crate) fn update_session_fd(
    checker: &File,
    guard: &Guard,
    config: &Config,
    session: &str,
) -> Result<Option<u64>> {
    let Some((show_mode, update_mode, scope)) = session_modes(guard, &config.agent, session)?
    else {
        return Ok(None);
    };
    let store = guard
        .session_store
        .as_ref()
        .ok_or("session store missing")?;
    let Some(state) = show_fd(checker, show_mode, store, scope, session)? else {
        return Ok(None);
    };
    if state.ended {
        return Ok(None);
    }
    send_session_update_fd(
        checker,
        &UpdateRequest {
            guard,
            config,
            mode: update_mode,
            store,
            scope,
            session,
            revision: state.revision,
        },
    )
    .map(Some)
}

struct UpdateRequest<'a> {
    guard: &'a Guard,
    config: &'a Config,
    mode: &'a str,
    store: &'a Path,
    scope: &'a str,
    session: &'a str,
    revision: u64,
}

fn send_session_update_fd(checker: &File, req: &UpdateRequest<'_>) -> Result<u64> {
    let request = session_request(
        req.guard,
        req.config,
        req.scope,
        req.session,
        Some(req.revision),
    )?;
    let command = checker_fd_command(checker, req.mode, req.store);
    let raw = hook::run_raw_piped(command, &request)?;
    if !raw.success {
        return Err(format!("independent checker {} failed: {}", req.mode, raw.stderr).into());
    }
    let result: Value = serde_json::from_slice(&raw.stdout)?;
    result["revision"]
        .as_u64()
        .ok_or_else(|| "session store update did not return a numeric revision".into())
}

/// Validate and atomically replace `rules` with `staged` through an already-verified open
/// checker file descriptor (`/proc/self/fd/<fd>`).
pub(crate) fn update_rules_file_fd(checker: &File, rules: &Path, staged: &Path) -> Result<()> {
    let mut command = checker_fd_base(checker);
    command.arg("rules-update").arg(rules).arg(staged);
    let output = crate::transport::output(&mut command, Duration::from_secs(6))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("tool-rule-hook rules-update failed: {}", stderr.trim()).into());
    }
    Ok(())
}

fn check_existing_codex(existing: &SessionState, guard: &Guard, config: &Config) -> Result<()> {
    if existing.ended {
        return Err("Codex session store binding is already ended; start a new session".into());
    }
    if existing.rules.as_deref() != guard.rules.as_deref() {
        return Err("Codex session store binding rules differ from role configuration".into());
    }
    check_existing_directory(existing, config)?;
    check_existing_verifier(existing, guard, config)?;
    check_existing_policy(existing, guard)
}

fn check_existing_directory(existing: &SessionState, config: &Config) -> Result<()> {
    if let Some(dir) = &existing.directory
        && !crate::core::same_cwd(dir.to_str(), &config.cwd)
    {
        return Err("Codex session store binding directory differs from role configuration".into());
    }
    Ok(())
}

fn check_existing_verifier(existing: &SessionState, guard: &Guard, config: &Config) -> Result<()> {
    let Some(actual) = &existing.verifier else {
        return Ok(());
    };
    if guard.verifier.is_none() {
        return require_null(actual, "verifier");
    }
    let expected = expected_verifier(guard, config)?;
    if *actual != expected {
        return Err("Codex session store binding verifier differs from role configuration".into());
    }
    Ok(())
}

fn check_existing_policy(existing: &SessionState, guard: &Guard) -> Result<()> {
    let Some(actual) = &existing.policy else {
        return Ok(());
    };
    let Some(rules_path) = guard.rules.as_deref() else {
        return require_null(actual, "policy");
    };
    if actual.is_null() {
        return Err(
            "Codex session store binding policy snapshot is null; differs from rules file".into(),
        );
    }
    let disk: Value = serde_json::from_slice(&std::fs::read(rules_path)?)?;
    if !policy_matches_disk(actual, &disk) {
        return Err("Codex session store binding policy snapshot differs from rules file".into());
    }
    Ok(())
}

fn require_null(actual: &Value, field: &str) -> Result<()> {
    if actual.is_null() {
        return Ok(());
    }
    Err(format!("Codex session store binding {field} differs from unrestricted role").into())
}

fn policy_matches_disk(stored: &Value, disk: &Value) -> bool {
    stored["base_dir"] == disk["base_dir"]
        && stored["entries"] == disk["entries"]
        && stored["feedback"] == disk["feedback"]
        && json_list_eq(stored.get("allow"), disk.get("allow"))
        && json_list_eq(stored.get("skip_source"), disk.get("skip_source"))
}

fn json_list_eq(left: Option<&Value>, right: Option<&Value>) -> bool {
    let empty = Value::Array(Vec::new());
    left.unwrap_or(&empty) == right.unwrap_or(&empty)
}

fn session_modes<'a>(
    guard: &'a Guard,
    agent: &AgentKind,
    session: &'a str,
) -> Result<Option<(&'static str, &'static str, &'a str)>> {
    if guard.session_store.is_none() {
        return Ok(None);
    }
    match agent {
        AgentKind::Codex => Ok(Some((
            "codex-session-show",
            "codex-session-update",
            session,
        ))),
        AgentKind::OpenCode => {
            let scope = guard
                .session_scope
                .as_deref()
                .ok_or("OpenCode session scope missing")?;
            Ok(Some(("session-show", "session-update", scope)))
        }
        AgentKind::Claude | AgentKind::Antigravity => Ok(None),
    }
}

/// Read-only `codex-session-show` / `session-show` query executed directly from an already-verified
/// open file descriptor (`/proc/self/fd/<fd>`) over OS pipes (zero tempfiles, no path TOCTOU).
pub(crate) fn query_session(
    checker: &File,
    guard: &Guard,
    agent: &AgentKind,
    session: &str,
) -> std::result::Result<Option<SessionState>, &'static str> {
    let Some((show_mode, _, scope)) =
        session_modes(guard, agent, session).map_err(|_| "session store configuration invalid")?
    else {
        return Ok(None);
    };
    let store = guard
        .session_store
        .as_deref()
        .ok_or("session store missing")?;
    let command = checker_fd_command(checker, show_mode, store);
    let raw = hook::run_raw_piped(command, &json!({"scope": scope, "session": session}))
        .map_err(|_| "trusted checker session query failed")?;
    parse_sanitized_show_output(&raw)
}

fn show_fd(
    checker: &File,
    mode: &str,
    store: &Path,
    scope: &str,
    session: &str,
) -> Result<Option<SessionState>> {
    let command = checker_fd_command(checker, mode, store);
    let raw = hook::run_raw_piped(command, &json!({"scope": scope, "session": session}))?;
    parse_show_output(mode, &raw)
}

fn checker_fd_base(checker: &File) -> Command {
    use std::os::unix::{io::AsRawFd, process::CommandExt};
    let raw_fd = checker.as_raw_fd();
    let mut command = Command::new(format!("/proc/self/fd/{raw_fd}"));
    // SAFETY: pre_exec runs in the forked child before execve; fcntl(F_SETFD, 0) is
    // async-signal-safe and clears CLOEXEC only on the verified fd so both ELF binaries
    // and shebang scripts execute the verified open inode without re-resolving paths.
    unsafe {
        command.pre_exec(move || clear_cloexec(raw_fd));
    }
    command
}

fn checker_fd_command(checker: &File, mode: &str, store: &Path) -> Command {
    let mut command = checker_fd_base(checker);
    command.arg(mode).arg(store);
    command
}

fn clear_cloexec(fd: std::os::unix::io::RawFd) -> std::io::Result<()> {
    // SAFETY: fcntl(F_SETFD, 0) is async-signal-safe and operates on the child's verified fd.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
    (rc >= 0)
        .then_some(())
        .ok_or_else(std::io::Error::last_os_error)
}

fn parse_sanitized_show_output(
    raw: &hook::RawOutput,
) -> std::result::Result<Option<SessionState>, &'static str> {
    if !raw.success {
        if raw.stderr.contains("session is unbound") {
            return Ok(None);
        }
        return Err("trusted checker session query failed (non-zero exit)");
    }
    serde_json::from_slice(&raw.stdout)
        .map(Some)
        .map_err(|_| "trusted checker returned invalid session state JSON")
}

fn show(guard: &Guard, mode: &str, scope: &str, session: &str) -> Result<Option<SessionState>> {
    let store = guard
        .session_store
        .as_ref()
        .ok_or("session store missing")?;
    let mut command = Command::new(&guard.checker);
    command.arg(mode).arg(store);
    let raw = hook::run_raw(command, &json!({"scope": scope, "session": session}))?;
    parse_show_output(mode, &raw)
}

fn parse_show_output(mode: &str, raw: &hook::RawOutput) -> Result<Option<SessionState>> {
    if !raw.success {
        if raw.stderr.contains("session is unbound") {
            return Ok(None);
        }
        return Err(format!("independent checker {mode} failed: {}", raw.stderr).into());
    }
    Ok(Some(serde_json::from_slice(&raw.stdout)?))
}

fn expected_verifier(guard: &Guard, config: &Config) -> Result<Value> {
    let verifier = guard.verifier.as_ref().ok_or("context verifier missing")?;
    let instance = config
        .feedback_instance
        .as_deref()
        .ok_or("role feedback instance missing")?;
    Ok(json!({
        "argv": [verifier, "tool-policy", "verify"],
        "context": guard.snapshot,
        "env": { feedback::INSTANCE_ENV: instance },
    }))
}

fn session_request(
    guard: &Guard,
    config: &Config,
    scope: &str,
    session: &str,
    expected_revision: Option<u64>,
) -> Result<Value> {
    let verifier = expected_verifier(guard, config)?;
    let mut body = json!({
        "scope": scope,
        "session": session,
        "directory": config.cwd,
        "rules": guard.rules,
        "verifier": verifier,
    });
    if let Some(revision) = expected_revision {
        body["expected_revision"] = json!(revision);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn race_detection_and_policy_match_helpers_handle_edges() {
        let race_err: Box<dyn std::error::Error> = "session already bound".into();
        let other_err: Box<dyn std::error::Error> = "permission denied".into();
        assert!(is_already_bound_race(race_err.as_ref()));
        assert!(!is_already_bound_race(other_err.as_ref()));

        let base = json!({
            "base_dir": "/repo",
            "entries": [{"argv": ["cargo", "test"], "label": "cargo test"}],
            "feedback": {"reason": "r", "responsibility": "o", "next": "n"},
            "allow": [["cargo", "test", "--test", "a"]],
        });
        let with_empty_skip = json!({
            "base_dir": "/repo",
            "entries": [{"argv": ["cargo", "test"], "label": "cargo test"}],
            "feedback": {"reason": "r", "responsibility": "o", "next": "n"},
            "allow": [["cargo", "test", "--test", "a"]],
            "skip_source": [],
        });
        assert!(policy_matches_disk(&base, &with_empty_skip));
        let mut drifted = with_empty_skip.clone();
        drifted["allow"] = json!([]);
        assert!(!policy_matches_disk(&base, &drifted));

        // Cover finish_codex_bind Ok, non-race Err, and race Err -> verify_raced_codex_bind.
        let dir = tempfile::tempdir().unwrap();
        let rules = dir.path().join("rules.json");
        std::fs::write(&rules, base.to_string()).unwrap();
        let checker = dir.path().join("checker.sh");
        let show_json = json!({
            "revision": 1,
            "ended": false,
            "rules": rules,
            "directory": dir.path(),
            "policy": base,
        });
        std::fs::write(
            &checker,
            format!("#!/bin/sh\nprintf '%s\\n' '{}'\n", show_json),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&checker, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let guard = Guard {
            snapshot: dir.path().join("snap.json"),
            checker,
            rules: Some(rules),
            verifier: None,
            codex_args: None,
            session_store: Some(dir.path().to_path_buf()),
            session_scope: None,
            settings: None,
            plugin: None,
        };
        let config: Config = serde_json::from_value(json!({
            "team": "t",
            "role": "audit",
            "runtime": "tui",
            "cwd": dir.path(),
            "store": dir.path().join("store"),
            "runtime_binary": "/bin/true",
            "runtime_version": "0.1",
            "agent": "codex",
            "agent_executable": "/bin/true",
            "agent_version": "1",
        }))
        .unwrap();
        finish_codex_bind(&guard, &config, "s1", Ok(())).unwrap();
        assert!(finish_codex_bind(&guard, &config, "s1", Err("boom".into())).is_err());
        finish_codex_bind(&guard, &config, "s1", Err("session already bound".into())).unwrap();

        // Explicit JSON null verifier/policy must be rejected when guard expects verifier/rules.
        let mut strict_guard = guard.clone();
        strict_guard.verifier = Some(PathBuf::from("/bin/true"));
        let mut strict_cfg = config.clone();
        strict_cfg.feedback_instance = Some("inst-1".into());
        let null_verifier: SessionState = serde_json::from_value(json!({
            "revision": 1, "ended": false, "rules": strict_guard.rules,
            "directory": dir.path(), "verifier": null, "policy": base,
        }))
        .unwrap();
        assert_eq!(null_verifier.verifier, Some(Value::Null));
        let verr = check_existing_codex(&null_verifier, &strict_guard, &strict_cfg)
            .unwrap_err()
            .to_string();
        assert!(verr.contains("verifier differs"), "{verr}");

        let null_policy: SessionState = serde_json::from_value(json!({
            "revision": 1, "ended": false, "rules": guard.rules,
            "directory": dir.path(), "verifier": null, "policy": null,
        }))
        .unwrap();
        assert_eq!(null_policy.policy, Some(Value::Null));
        let perr = check_existing_codex(&null_policy, &guard, &config)
            .unwrap_err()
            .to_string();
        assert!(perr.contains("policy snapshot is null"), "{perr}");

        // Unrestricted guard accepts explicit null verifier/policy and rejects non-null values.
        let mut open_guard = guard.clone();
        open_guard.rules = None;
        let open_null: SessionState = serde_json::from_value(json!({
            "revision": 1, "ended": false, "rules": null,
            "directory": dir.path(), "verifier": null, "policy": null,
        }))
        .unwrap();
        check_existing_codex(&open_null, &open_guard, &config).unwrap();
        let open_nonnull: SessionState = serde_json::from_value(json!({
            "revision": 1, "ended": false, "rules": null,
            "directory": dir.path(), "verifier": {"argv": ["/x"]}, "policy": null,
        }))
        .unwrap();
        assert!(check_existing_codex(&open_nonnull, &open_guard, &config).is_err());
    }
}
