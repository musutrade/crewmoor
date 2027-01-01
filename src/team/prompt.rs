//! Deferred single-shot `initial_prompt` delivery for Antigravity roles.
//!
//! Passing `agy --prompt-interactive` at process launch runs `HandleUserInput`
//! before cold login and experiment refresh finish, which can cause `agy` to
//! skip `SessionStart`, `PreInvocation`, and `Stop` hooks for the initial
//! conversation. Starting Antigravity without `--prompt-interactive`, waiting a
//! bounded settle window per role from launch, verifying target identity, and
//! submitting `initial_prompt` once avoids that cold-start race.

use crate::{
    Result,
    config::{AgentKind, Runtime},
    core,
    native::{Native, Runner, strings},
    record::Record,
    tui,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// Delay before submitting a deferred Antigravity `initial_prompt` in ms (`0` uses argv).
pub const ANTIGRAVITY_PROMPT_DELAY_ENV: &str = "CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS";
pub const DEFAULT_ANTIGRAVITY_PROMPT_DELAY_MS: u64 = 10_000;

/// One launched Antigravity role awaiting its single deferred `initial_prompt`.
pub struct Deferred {
    pub index: usize,
    pub role: String,
    pub record: Record,
    pub prompt: String,
    pub launched_at: Instant,
}

pub fn delay() -> Duration {
    parse_delay(std::env::var(ANTIGRAVITY_PROMPT_DELAY_ENV).ok().as_deref())
}

pub fn parse_delay(raw: Option<&str>) -> Duration {
    super::parse_ms(raw, DEFAULT_ANTIGRAVITY_PROMPT_DELAY_MS)
}

pub fn should_defer(agent: &AgentKind, initial_prompt: Option<&str>, delay: Duration) -> bool {
    *agent == AgentKind::Antigravity && initial_prompt.is_some() && !delay.is_zero()
}

pub(crate) fn deliver_bound_codex_prompt(
    dir: &Path,
    binding: &crate::message::Binding,
    member: &crate::message::Member,
    transport: &impl crate::message::Transport,
) -> Result<bool> {
    let role = &member.context.registration.role;
    let record = Record::load(&super::launch_root(dir, role))?;
    if !record.config.codex_defers_prompt() {
        return Ok(false);
    }
    let Some(prompt) = record.config.initial_prompt.as_deref() else {
        return Ok(false);
    };
    let marker = super::role_dir(dir, role).join("initial-prompt.sent");
    if marker.exists() {
        return Ok(false);
    }
    send_bound_prompt(binding, member, prompt, transport)?;
    crate::fs_util::write_new_atomic(&marker, b"1")?;
    Ok(true)
}

fn send_bound_prompt(
    binding: &crate::message::Binding,
    member: &crate::message::Member,
    prompt: &str,
    transport: &impl crate::message::Transport,
) -> Result<()> {
    let args = match binding.config.runtime {
        Runtime::Tui => strings(&["agent", "prompt", &member.handle, prompt]),
        Runtime::Core => strings(&["send", &member.handle, prompt]),
    };
    let reply = transport.call(&binding.config, &args)?;
    verify_bound_prompt_reply(&binding.config.runtime, &reply)
}

fn verify_bound_prompt_reply(runtime: &Runtime, reply: &Value) -> Result<()> {
    match runtime {
        Runtime::Core => {
            reply["turn"]
                .as_u64()
                .ok_or("missing core deferred Codex initial prompt turn")?;
            Ok(())
        }
        Runtime::Tui => {
            if reply["type"] != "agent_prompted" {
                return Err("Herdr did not acknowledge the deferred Codex initial prompt".into());
            }
            Ok(())
        }
    }
}

pub fn deliver_all(
    dir: &Path,
    items: Vec<Deferred>,
    roles: &mut [Value],
    delay: Duration,
    now: &mut impl FnMut() -> Instant,
    pause: &mut impl FnMut(Duration),
    send: &mut impl FnMut(&Record, &str) -> Result<()>,
) -> Result<()> {
    for item in items {
        let elapsed = now().saturating_duration_since(item.launched_at);
        let remaining = delay.saturating_sub(elapsed);
        if !remaining.is_zero() {
            pause(remaining);
        }
        send(&item.record, &item.prompt).map_err(|e| {
            format!(
                "team {} role {} deferred initial_prompt delivery failed: {e}",
                dir.display(),
                item.role
            )
        })?;
        roles[item.index]["initial_prompt_delivery"] = json!("deferred-accepted");
    }
    Ok(())
}

pub fn deliver_native(record: &Record, prompt: &str) -> Result<()> {
    record.guard()?;
    match record.config.runtime {
        Runtime::Core => deliver_core(record, prompt, &Native, &mut core_send_native),
        Runtime::Tui => deliver_tui(record, prompt, &Native),
    }
}

pub(crate) fn deliver_core(
    record: &Record,
    prompt: &str,
    runner: &impl Runner,
    send_rpc: &mut impl FnMut(&Record, &str, &str) -> Result<Value>,
) -> Result<()> {
    let value = core::target(record, runner)?;
    if value["state"] != "live" {
        return Err("core terminal is not live for deferred initial prompt".into());
    }
    let handle = record
        .handle
        .as_deref()
        .ok_or("missing returned terminal")?;
    let reply = send_rpc(record, handle, prompt)?;
    reply["turn"]
        .as_u64()
        .ok_or("missing core deferred initial prompt turn")?;
    Ok(())
}

pub(crate) fn core_send_params(handle: &str, prompt: &str) -> Value {
    json!({"terminal": handle, "text": prompt, "force": false, "wait": false})
}

fn core_send_native(record: &Record, handle: &str, prompt: &str) -> Result<Value> {
    core_send_with(record, handle, prompt, crate::message::core_send_timeout())
}

fn core_send_with(
    record: &Record,
    handle: &str,
    prompt: &str,
    timeout: Result<Duration>,
) -> Result<Value> {
    let limit = timeout?;
    crate::app::exchange_within(
        &record.socket(),
        "terminal.send",
        core_send_params(handle, prompt),
        limit,
    )
}

pub(crate) fn deliver_tui(record: &Record, prompt: &str, runner: &impl Runner) -> Result<()> {
    let _ = tui::target(record, runner)?;
    let handle = record.handle.as_deref().ok_or("missing returned pane")?;
    let reply = runner.call(record, &strings(&["agent", "prompt", handle, prompt]))?;
    if reply["type"] != "agent_prompted" {
        return Err("Herdr did not acknowledge the deferred Antigravity initial prompt".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Config, Runtime},
        native::Runner,
        process,
    };
    use std::cell::RefCell;

    struct StubRunner {
        responses: RefCell<Vec<Result<Value>>>,
        calls: RefCell<Vec<Vec<String>>>,
    }
    impl StubRunner {
        fn new(responses: Vec<Result<Value>>) -> Self {
            Self {
                responses: RefCell::new(responses),
                calls: RefCell::new(Vec::new()),
            }
        }
    }
    impl Runner for StubRunner {
        fn boot(&self, _: &Record) -> Result<process::Identity> {
            Err("unexpected boot".into())
        }
        fn call(&self, _: &Record, args: &[String]) -> Result<Value> {
            self.calls.borrow_mut().push(args.to_vec());
            self.responses.borrow_mut().remove(0)
        }
        fn absent(&self, _: &Record, _: &[String]) -> Result<()> {
            Err("unexpected absent".into())
        }
    }

    fn stub_record(runtime: Runtime, cwd: &Path) -> Record {
        let config = Config {
            schema_version: None,
            team: "t".into(),
            role: "dev".into(),
            runtime,
            cwd: cwd.to_path_buf(),
            store: cwd.join("store"),
            endpoint_dir: None,
            runtime_binary: Path::new("/bin/true").to_path_buf(),
            runtime_version: "hc 0.1.23".into(),
            agent: AgentKind::Antigravity,
            agent_executable: Path::new("/bin/true").to_path_buf(),
            agent_version: Some("1.5.31".into()),
            agent_args: Vec::new(),
            app: None,
            app_target: None,
            host: None,
            feedback_instance: None,
            initial_prompt: Some("hello".into()),
            opencode: None,
            feedback_registry: None,
            tool_guard: None,
            workspace_label: None,
            label: None,
            team_workspace: None,
            team_project: None,
            trust_cwd: false,
            defer_initial_prompt: true,
            auto_compact_override: None,
        };
        let mut record = Record::prepare(config, &cwd.join("launch")).unwrap();
        record.handle = Some("t1".into());
        record.created_ms = Some(123);
        record.terminal_id = Some("term1".into());
        record.workspace_id = Some("ws1".into());
        record
    }

    #[test]
    fn parse_delay_and_should_defer_cover_default_override_and_zero() {
        assert_eq!(
            parse_delay(None),
            Duration::from_millis(DEFAULT_ANTIGRAVITY_PROMPT_DELAY_MS)
        );
        assert_eq!(
            parse_delay(Some("invalid")),
            Duration::from_millis(DEFAULT_ANTIGRAVITY_PROMPT_DELAY_MS)
        );
        assert_eq!(parse_delay(Some("0")), Duration::ZERO);
        assert_eq!(parse_delay(Some("4500")), Duration::from_millis(4500));
        let _ = delay();
        assert!(should_defer(
            &AgentKind::Antigravity,
            Some("hi"),
            Duration::from_millis(1)
        ));
        assert!(!should_defer(
            &AgentKind::Antigravity,
            None,
            Duration::from_millis(1)
        ));
        assert!(!should_defer(
            &AgentKind::Antigravity,
            Some("hi"),
            Duration::ZERO
        ));
        assert!(!should_defer(
            &AgentKind::Codex,
            Some("hi"),
            Duration::from_millis(1)
        ));
        assert_eq!(
            core_send_params("t9", "init"),
            json!({"terminal": "t9", "text": "init", "force": false, "wait": false})
        );
    }

    #[test]
    fn deliver_core_checks_live_state_and_turn_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let record = stub_record(Runtime::Core, dir.path());
        let get_ok = json!({
            "address": "t1",
            "created_ms": 123,
            "state": "live",
            "cwd": dir.path().to_str().unwrap(),
            "argv": crate::core::launch_argv(&record),
            "labels": {
                "crewmoor-owner": record.owner,
                "crewmoor-team": record.config.team,
            }
        });
        let runner = StubRunner::new(vec![Ok(get_ok.clone())]);
        let sent = RefCell::new(Vec::new());
        deliver_core(&record, "hello", &runner, &mut |_, handle, prompt| {
            sent.borrow_mut()
                .push((handle.to_string(), prompt.to_string()));
            Ok(json!({"turn": 1}))
        })
        .unwrap();
        assert_eq!(*sent.borrow(), vec![("t1".into(), "hello".into())]);

        let mut not_live = get_ok.clone();
        not_live["state"] = json!("finished");
        let runner_dead = StubRunner::new(vec![Ok(not_live)]);
        let err = deliver_core(
            &record,
            "hello",
            &runner_dead,
            &mut |_, _, _| unreachable!(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("not live"), "{err}");

        let runner_no_turn = StubRunner::new(vec![Ok(get_ok)]);
        let err = deliver_core(&record, "hello", &runner_no_turn, &mut |_, _, _| {
            Ok(json!({}))
        })
        .unwrap_err();
        assert!(err.to_string().contains("turn"), "{err}");
        assert!(core_send_native(&record, "t1", "hello").is_err());

        // Invalid/unreadable herdr-core config must fail closed BEFORE connecting to core socket.
        std::fs::create_dir_all(record.socket().parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(record.socket()).unwrap();
        listener.set_nonblocking(true).unwrap();
        let bad_cfg = dir.path().join("bad-herdr-core.toml");
        std::fs::write(&bad_cfg, "draft_wait = \"bad\"\n").unwrap();
        let cfg_err = core_send_with(
            &record,
            "t1",
            "hello",
            crate::message::resolve_core_send_timeout(None, Some(&bad_cfg)),
        )
        .unwrap_err()
        .to_string();
        assert!(
            cfg_err.contains(crate::message::CORE_SEND_TIMEOUT_ENV),
            "{cfg_err}"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn deliver_tui_checks_target_and_agent_prompted_reply() {
        let dir = tempfile::tempdir().unwrap();
        let record = stub_record(Runtime::Tui, dir.path());
        let pane_ok = json!({
            "pane": {
                "pane_id": "t1",
                "terminal_id": "term1",
                "workspace_id": "ws1"
            }
        });
        let runner = StubRunner::new(vec![
            Ok(pane_ok.clone()),
            Ok(json!({"type": "agent_prompted"})),
        ]);
        deliver_tui(&record, "hello", &runner).unwrap();
        assert_eq!(
            runner.calls.borrow()[1],
            vec!["agent", "prompt", "t1", "hello"]
        );

        let runner_bad = StubRunner::new(vec![Ok(pane_ok), Ok(json!({"type": "other"}))]);
        let err = deliver_tui(&record, "hello", &runner_bad).unwrap_err();
        assert!(err.to_string().contains("did not acknowledge"), "{err}");
        assert!(deliver_native(&record, "hello").is_err());

        verify_bound_prompt_reply(&Runtime::Core, &json!({"turn": 1})).unwrap();
        assert!(verify_bound_prompt_reply(&Runtime::Core, &json!({})).is_err());
        verify_bound_prompt_reply(&Runtime::Tui, &json!({"type": "agent_prompted"})).unwrap();
        assert!(verify_bound_prompt_reply(&Runtime::Tui, &json!({"type": "bad"})).is_err());
    }
}
