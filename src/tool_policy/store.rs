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
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[derive(Debug, Deserialize)]
pub(crate) struct SessionState {
    pub revision: u64,
    pub ended: bool,
    pub rules: Option<PathBuf>,
}

/// Bind a Codex session in `tool-rule-hook`'s plugin store before the first business message.
/// Idempotently reuses an active binding with identical rules; rejects ended or mismatched bindings.
pub(crate) fn bind_codex(guard: &Guard, config: &Config, session: &str) -> Result<()> {
    if !guard.codex_uses_store(&config.agent) {
        return Ok(());
    }
    if let Some(existing) = show(guard, "codex-session-show", session, session)? {
        return check_existing_codex(&existing, guard.rules.as_deref());
    }
    send_codex_bind(guard, config, session)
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

/// Close an active Codex session store binding with a tombstone; unbound or ended is idempotent.
pub(crate) fn end_codex(guard: &Guard, session: &str) -> Result<()> {
    let Some(store) = &guard.session_store else {
        return Ok(());
    };
    let Some(state) = show(guard, "codex-session-show", session, session)? else {
        return Ok(());
    };
    if state.ended {
        return Ok(());
    }
    send_codex_end(guard, store, session, state.revision)
}

fn send_codex_end(guard: &Guard, store: &Path, session: &str, revision: u64) -> Result<()> {
    let mut command = Command::new(&guard.checker);
    command.arg("codex-session-end").arg(store);
    let request = json!({
        "scope": session,
        "session": session,
        "expected_revision": revision,
    });
    let result = hook::forward(command, &request)?;
    if result["ended"] != true {
        return Err("Codex session store end was not confirmed".into());
    }
    Ok(())
}

/// Atomically refresh an active Codex or OpenCode session store snapshot using CAS revision.
/// Returns `Ok(None)` when no active binding exists in the store.
pub(crate) fn update_session(guard: &Guard, config: &Config, session: &str) -> Result<Option<u64>> {
    let Some((show_mode, update_mode, scope)) = session_modes(guard, &config.agent, session)?
    else {
        return Ok(None);
    };
    let Some(state) = show(guard, show_mode, scope, session)? else {
        return Ok(None);
    };
    if state.ended {
        return Ok(None);
    }
    send_session_update(guard, config, update_mode, scope, session, state.revision).map(Some)
}

fn send_session_update(
    guard: &Guard,
    config: &Config,
    update_mode: &str,
    scope: &str,
    session: &str,
    revision: u64,
) -> Result<u64> {
    let store = guard
        .session_store
        .as_ref()
        .ok_or("session store missing")?;
    let request = session_request(guard, config, scope, session, Some(revision))?;
    let mut command = Command::new(&guard.checker);
    command.arg(update_mode).arg(store);
    let result = hook::forward(command, &request)?;
    result["revision"]
        .as_u64()
        .ok_or_else(|| "session store update did not return a numeric revision".into())
}

/// Validate and atomically replace `rules` with `staged` through `tool-rule-hook rules-update`.
pub(crate) fn update_rules_file(checker: &Path, rules: &Path, staged: &Path) -> Result<()> {
    let mut command = Command::new(checker);
    command.arg("rules-update").arg(rules).arg(staged);
    let output = crate::transport::output(&mut command, Duration::from_secs(6))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("tool-rule-hook rules-update failed: {}", stderr.trim()).into());
    }
    Ok(())
}

fn check_existing_codex(existing: &SessionState, expected_rules: Option<&Path>) -> Result<()> {
    if existing.ended {
        return Err("Codex session store binding is already ended; start a new session".into());
    }
    if existing.rules.as_deref() != expected_rules {
        return Err("Codex session store binding rules differ from role configuration".into());
    }
    Ok(())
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
    checker: &std::fs::File,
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

fn checker_fd_command(checker: &std::fs::File, mode: &str, store: &Path) -> Command {
    use std::os::unix::{io::AsRawFd, process::CommandExt};
    let raw_fd = checker.as_raw_fd();
    let mut command = Command::new(format!("/proc/self/fd/{raw_fd}"));
    command.arg(mode).arg(store);
    // SAFETY: pre_exec runs in the forked child before execve; fcntl(F_SETFD, 0) is
    // async-signal-safe and clears CLOEXEC only on the verified fd so both ELF binaries
    // and shebang scripts execute the verified open inode without re-resolving paths.
    unsafe {
        command.pre_exec(move || clear_cloexec(raw_fd));
    }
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

fn session_request(
    guard: &Guard,
    config: &Config,
    scope: &str,
    session: &str,
    expected_revision: Option<u64>,
) -> Result<Value> {
    let verifier = guard.verifier.as_ref().ok_or("context verifier missing")?;
    let instance = config
        .feedback_instance
        .as_deref()
        .ok_or("role feedback instance missing")?;
    let mut body = json!({
        "scope": scope,
        "session": session,
        "directory": config.cwd,
        "rules": guard.rules,
        "verifier": {
            "argv": [verifier, "tool-policy", "verify"],
            "context": guard.snapshot,
            "env": { feedback::INSTANCE_ENV: instance },
        },
    });
    if let Some(revision) = expected_revision {
        body["expected_revision"] = json!(revision);
    }
    Ok(body)
}
