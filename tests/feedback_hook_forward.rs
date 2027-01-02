#[path = "support/agents.rs"]
mod agents;
#[path = "support/hook.rs"]
mod hook;
#[path = "support/running_team.rs"]
mod running_team;
use crewmoor::{
    config::{AgentKind, Runtime},
    feedback::{self, Evidence, Registration},
    issue::{self, Assignment},
    message::{Binding, Bounded, Config, Native, Peer, Transport},
};
use serde_json::{Value, json};
use std::{
    cell::Cell, fs, os::unix::net::UnixListener, path::Path, process::Command, time::Duration,
};

// ---------------------------------------------------------------------------
// Test infrastructure
// ---------------------------------------------------------------------------

struct Fixture {
    dir: tempfile::TempDir,
    _socket: UnixListener,
    binding: Binding,
    trace: Trace,
    _agents: agents::Agents,
    worker_instance: String,
    dispatcher_instance: String,
}

#[derive(Default)]
struct Trace {
    submissions: Cell<usize>,
    fail_prompt: Cell<bool>,
    /// The shared deadline runs out after the route checks, right at the prompt call.
    exhaust_at_prompt: Cell<bool>,
}

impl Transport for Trace {
    fn call(&self, config: &Config, args: &[String]) -> crewmoor::Result<Value> {
        let prompt = args.get(1).map(String::as_str) == Some("prompt");
        if prompt && self.exhaust_at_prompt.get() {
            return Bounded::new(Duration::ZERO).call(config, args);
        }
        if prompt {
            self.submissions.set(self.submissions.get() + 1);
            if self.fail_prompt.get() {
                return Err("synthetic timeout".into());
            }
        }
        Native.call(config, args)
    }
}

impl Fixture {
    fn new() -> Self {
        Self::with_worker_agent(AgentKind::Codex)
    }

    fn new_antigravity_worker() -> Self {
        Self::with_agents(AgentKind::Codex, AgentKind::Antigravity)
    }

    fn new_antigravity_pair() -> Self {
        Self::with_agents(AgentKind::Antigravity, AgentKind::Antigravity)
    }

    fn with_worker_agent(worker_agent: AgentKind) -> Self {
        Self::with_agents(AgentKind::Codex, worker_agent)
    }

    fn with_agents(dispatcher_agent: AgentKind, worker_agent: AgentKind) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let dispatcher_instance = register_agent(
            dir.path(),
            "dispatcher",
            dispatcher_agent.clone(),
            "dispatcher-session",
        );
        let worker_instance =
            register_agent(dir.path(), "worker", worker_agent.clone(), "worker-session");
        let mut config = Config {
            runtime: Runtime::Tui,
            host_spec: None,
            runtime_binary: env!("CARGO_BIN_EXE_transport-fixture").into(),
            socket: socket.clone(),
            feedback_registry: dir.path().into(),
            worker_constraint: None,
            team_config: None,
            dispatcher: Peer {
                instance: dispatcher_instance.clone(),
                handle: "w1:p1".into(),
                agent_executable: Some(agents::EXECUTABLE.into()),
                launch: None,
            },
            worker: Peer {
                instance: worker_instance.clone(),
                handle: "w1:p2".into(),
                agent_executable: Some(agents::EXECUTABLE.into()),
                launch: None,
            },
        };
        running_team::configure(&mut config, "hook-forward-test", "dispatcher", "worker");
        let spawned = agents::Agents::spawn(
            dir.path(),
            &[
                ("w1:p1", proc_name(&dispatcher_agent)),
                ("w1:p2", proc_name(&worker_agent)),
            ],
        );
        let state = json!({
            "w1:p1": peer_state(&dispatcher_agent, "w1:p1", "one", "dispatcher-session", "idle"),
            "w1:p2": peer_state(&worker_agent, "w1:p2", "two", "worker-session", "working"),
            "processes": spawned.processes(),
        });
        fs::write(
            socket.with_extension("json"),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
        let binding = Binding::bind(config, &Native).unwrap();
        // Write binding-ref so the hook callback can forward events.
        let binding_path = dir.path().join("test-binding.json");
        fs::write(&binding_path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
        feedback::write_binding_ref(dir.path(), &worker_instance, &binding_path).unwrap();
        Self {
            _socket: listener,
            binding,
            trace: Trace::default(),
            _agents: spawned,
            worker_instance,
            dispatcher_instance,
            dir,
        }
    }

    fn antigravity_worker_stop(
        &self,
        session: &str,
        fully_idle: Option<bool>,
        continuation_active: Option<bool>,
    ) -> feedback::HookOutcome {
        let mut payload = json!({
            "conversationId": session,
            "cwd": self.dir.path(),
            "hookEventName": "Stop",
        });
        if let Some(idle) = fully_idle {
            payload["fullyIdle"] = json!(idle);
        }
        if let Some(active) = continuation_active {
            payload["continuationActive"] = json!(active);
        }
        feedback::process_hook_event(
            "antigravity",
            self.dir.path(),
            &self.worker_instance,
            &serde_json::to_vec(&payload).unwrap(),
            &self.trace,
        )
    }

    fn hook_event(&self, role: &str, session: &str, event: &str) -> feedback::HookOutcome {
        let instance = if role == "worker" {
            &self.worker_instance
        } else {
            &self.dispatcher_instance
        };
        let payload = json!({
            "session_id": session,
            "cwd": self.dir.path(),
            "hook_event_name": event,
        });
        feedback::process_hook_event(
            "codex",
            self.dir.path(),
            instance,
            &serde_json::to_vec(&payload).unwrap(),
            &self.trace,
        )
    }

    fn worker_hook(&self, event: &str) -> bool {
        self.hook_event("worker", "worker-session", event).recorded
    }

    fn worker_root(&self) -> std::path::PathBuf {
        self.dir
            .path()
            .join("instances")
            .join(&self.worker_instance)
    }

    fn set_state(&self, key: &str, value: Value) {
        let path = self.binding.config.socket.with_extension("json");
        let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        state[key] = value;
        fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    }

    fn events(&self) -> Vec<Value> {
        feedback::show(self.dir.path(), &self.worker_instance).unwrap()["events"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn submissions(&self) -> usize {
        self.trace.submissions.get()
    }

    fn last_text(&self) -> String {
        let submitted: Value = serde_json::from_slice(
            &fs::read(self.binding.config.socket.with_extension("submitted")).unwrap(),
        )
        .unwrap();
        let text = submitted["args"][4].as_str().unwrap();
        text.to_owned()
    }

    fn last_message_content(&self) -> Value {
        let text = self.last_text();
        assert!(
            text.starts_with("【CrewMoor 系统通知】worker → dispatcher · "),
            "unexpected system notice header: {text}"
        );
        assert!(
            !text.contains("── 角色约束 ──"),
            "system notice must omit recipient_constraints"
        );
        let fact_line = text.lines().last().unwrap().strip_prefix("事实：").unwrap();
        let fact: Value = serde_json::from_str(fact_line).unwrap();
        assert!(fact.get("task").is_none());
        assert!(fact.get("evidence").is_none());
        assert_system_notice_kind(&text, &fact);
        fact
    }

    fn last_event(&self) -> Value {
        let view = feedback::show(self.dir.path(), &self.worker_instance).unwrap();
        view["events"]
            .as_array()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or(Value::Null)
    }
}

fn register(dir: &Path, role: &str, session: &str) -> String {
    register_agent(dir, role, AgentKind::Codex, session)
}

fn register_agent(dir: &Path, role: &str, agent: AgentKind, session: &str) -> String {
    feedback::register(
        dir,
        Registration {
            team: "hook-forward-test".into(),
            role: role.into(),
            task: "issue6-step3".into(),
            cwd: dir.to_path_buf(),
            agent,
            agent_version: Some("synthetic".into()),
            evidence: Evidence::Synthetic,
            native_session_id: Some(session.into()),
        },
    )
    .unwrap()
    .instance
}

fn agent(pane: &str, terminal: &str, session: &str) -> Value {
    json!({
        "agent": "codex",
        "pane_id": pane,
        "terminal_id": terminal,
        "workspace_id": "w1",
        "agent_session": {"kind": "id", "value": session},
        "agent_status": "working",
    })
}

// ---------------------------------------------------------------------------
// Test cases
// ---------------------------------------------------------------------------

#[test]
fn only_bound_worker_events_are_forwarded_unbound_instance_is_skipped() {
    let fixture = Fixture::new();
    // Register an unbound worker (no binding-ref written).
    let unbound = register(fixture.dir.path(), "other", "other-session");
    let payload = json!({
        "session_id": "other-session",
        "cwd": fixture.dir.path(),
        "hook_event_name": "Stop",
    });
    let outcome = feedback::process_hook_event(
        "codex",
        fixture.dir.path(),
        &unbound,
        &serde_json::to_vec(&payload).unwrap(),
        &fixture.trace,
    );
    assert!(outcome.recorded);
    assert!(outcome.forward_error.is_none());
    assert_eq!(fixture.submissions(), 0, "unbound worker must not forward");

    // Bound worker SessionEnd fires transport.
    assert!(fixture.worker_hook("SessionEnd"));
    assert_eq!(
        fixture.submissions(),
        1,
        "bound worker SessionEnd must forward"
    );
}

#[test]
fn event_filter_only_sessionend_forwarded_stop_and_others_stay_local() {
    let fixture = Fixture::new();
    // SessionStart, UserPromptSubmit, and Stop are collected locally but never forwarded.
    for event in ["SessionStart", "UserPromptSubmit", "Stop"] {
        assert!(fixture.worker_hook(event));
    }
    assert_eq!(
        fixture.submissions(),
        0,
        "SessionStart/UserPromptSubmit/Stop must stay local-only"
    );

    // SessionEnd is forwarded.
    assert!(fixture.worker_hook("SessionEnd"));
    assert_eq!(fixture.submissions(), 1, "SessionEnd must forward");
}

#[test]
fn forwarded_system_notices_use_slim_compact_wire_without_constraints_or_duplicate_json() {
    let fixture = Fixture::new();
    assert!(fixture.worker_hook("SessionEnd"));
    let text = fixture.last_text();
    assert!(text.starts_with("【CrewMoor 系统通知】worker → dispatcher · 会话结束\n"));
    assert!(text.contains("团队 hook-forward-test · 角色 worker（codex） · 事件 SessionEnd"));
    assert!(!text.contains("── 角色约束 ──"));
    assert_eq!(text.matches("事实：").count(), 1);
    let fact = fixture.last_message_content();
    assert_eq!(fact["record"]["source"], "native-hook");
    assert_eq!(fact["record"]["event"], "SessionEnd");
    assert_eq!(fact["record"], fixture.events()[0]);
}

#[test]
fn halt_exception_session_rejected_forwarded_as_system_halt_notification() {
    let fixture = Fixture::new();
    // Normal Stop stays local-only.
    assert!(fixture.worker_hook("Stop"));
    assert_eq!(fixture.submissions(), 0);

    // Simulate /clear: a new session arrives. Ingest fails; rejection written and forwarded.
    let rejected = fixture.hook_event("worker", "after-clear", "Stop");
    assert!(
        !rejected.recorded,
        "session mismatch is not a recorded Hook event"
    );
    assert!(rejected.forward_error.is_none());
    assert_eq!(
        fixture.submissions(),
        1,
        "session-rejected must still forward as halt"
    );

    let content = fixture.last_message_content();
    assert_eq!(content["system_halt_notification"], true);
    assert_eq!(content["record"]["source"], feedback::REJECTED);
    assert_eq!(content["record"]["native_session_id"], "after-clear");
}

#[test]
fn forwarding_transport_failure_marks_result_unknown_but_record_exists_and_hook_returns_empty() {
    let fixture = Fixture::new();
    fixture.trace.fail_prompt.set(true);
    let outcome = fixture.hook_event("worker", "worker-session", "SessionEnd");
    assert!(outcome.recorded, "the SessionEnd itself is recorded");
    let error = outcome.forward_error.expect("failed forward is reported");
    assert!(error.contains("unconfirmed"), "{error}");
    assert_eq!(
        fixture.submissions(),
        1,
        "exactly one attempt, never resent"
    );
    let events = fixture.events();
    let [ended, note] = events.as_slice() else {
        panic!("expected the SessionEnd and one unconfirmed note: {events:?}");
    };
    assert_eq!(
        (&ended["source"], &ended["event"]),
        (&json!("native-hook"), &json!("SessionEnd"))
    );
    assert_eq!(note["source"], feedback::UNCONFIRMED);
    assert_eq!(note["event"], "SessionEnd");
    assert_eq!(note["native"]["error"], "submission-unconfirmed");
    assert_eq!(
        note["native"]["forwarded_received_ms"],
        ended["received_ms"]
    );
    assert_eq!(note["native"]["halt"], false);
    // The note is not a session change: a later normal send still passes the sender check.
    fixture.trace.fail_prompt.set(false);
    assert!(
        fixture
            .hook_event("worker", "worker-session", "SessionEnd")
            .forward_error
            .is_none()
    );
    assert_eq!(fixture.submissions(), 2);
}

#[test]
fn dispatcher_events_are_never_forwarded() {
    let fixture = Fixture::new();
    // Send SessionEnd on the dispatcher instance. No binding-ref exists for it.
    let payload = json!({
        "session_id": "dispatcher-session",
        "cwd": fixture.dir.path(),
        "hook_event_name": "SessionEnd",
    });
    let outcome = feedback::process_hook_event(
        "codex",
        fixture.dir.path(),
        &fixture.dispatcher_instance,
        &serde_json::to_vec(&payload).unwrap(),
        &fixture.trace,
    );
    assert!(outcome.recorded);
    assert!(outcome.forward_error.is_none());
    assert_eq!(
        fixture.submissions(),
        0,
        "dispatcher SessionEnd must never be forwarded"
    );
}

#[test]
fn hook_forward_subprocess_returns_empty_json_records_and_forwards() {
    let fixture = Fixture::new();
    let payload = json!({
        "session_id": "worker-session",
        "cwd": fixture.dir.path(),
        "hook_event_name": "SessionEnd",
    });
    let input = serde_json::to_vec(&payload).unwrap();
    let output = hook::run(
        "codex",
        fixture.dir.path(),
        &[
            (feedback::INSTANCE_ENV, &fixture.worker_instance),
            // Under parallel llvm-cov, 9 coverage-instrumented fixture calls can exceed 8 s.
            ("CREWMOOR_FORWARD_BUDGET_MS", "25000"),
        ],
        Some(&input),
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"{}\n");
    let last = fixture.last_event();
    assert_eq!(
        last["source"],
        "native-hook",
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(last["event"], "SessionEnd");
    assert_eq!(
        fixture.last_message_content()["record"]["event"],
        "SessionEnd"
    );
}

#[test]
fn exhausted_forward_budget_starts_no_native_call_and_keeps_the_record() {
    let fixture = Fixture::new();
    let payload = json!({
        "session_id": "worker-session",
        "cwd": fixture.dir.path(),
        "hook_event_name": "SessionEnd",
    });
    let outcome = feedback::process_hook_event(
        "codex",
        fixture.dir.path(),
        &fixture.worker_instance,
        &serde_json::to_vec(&payload).unwrap(),
        &Bounded::new(Duration::ZERO),
    );
    assert!(outcome.recorded);
    assert!(outcome.forward_error.is_some());
    let socket = &fixture.binding.config.socket;
    assert!(!socket.with_extension("submitted").exists());
    let events = fixture.events();
    assert_eq!(events[0]["event"], "SessionEnd");
    assert_eq!(events[1]["source"], feedback::UNCONFIRMED);
    assert_eq!(events[1]["native"]["error"], "not-submitted");
}

#[test]
fn a_failed_append_under_a_held_lock_never_resends_an_old_rejection() {
    let fixture = Fixture::new();
    assert!(!fixture.hook_event("worker", "after-clear", "Stop").recorded);
    assert_eq!(
        fixture.submissions(),
        1,
        "the native rejection is forwarded once"
    );
    let before = fixture.events().len();
    let held = crewmoor::record::Lock::take(&fixture.worker_root()).unwrap();
    for session in ["worker-session", "after-clear"] {
        let outcome = fixture.hook_event("worker", session, "Stop");
        assert!(!outcome.recorded, "{session}");
        assert!(outcome.forward_error.is_none(), "{session}");
    }
    drop(held);
    assert_eq!(
        fixture.submissions(),
        1,
        "nothing written, nothing forwarded"
    );
    assert_eq!(fixture.events().len(), before);
}

#[test]
fn a_hook_appended_while_the_binding_is_read_does_not_replace_the_forwarded_stop() {
    let fixture = Fixture::new();
    let fifo = fixture.dir.path().join("binding.fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let binding = fs::read(fixture.dir.path().join("test-binding.json")).unwrap();
    fs::write(
        fixture.worker_root().join("binding-ref.json"),
        serde_json::to_vec(&json!({"binding": fifo})).unwrap(),
    )
    .unwrap();
    let (dir, instance) = (
        fixture.dir.path().to_path_buf(),
        fixture.worker_instance.clone(),
    );
    // Opening the FIFO blocks until the callback reads the binding, i.e. after its append.
    let writer = std::thread::spawn(move || {
        let mut pipe = fs::OpenOptions::new().write(true).open(&fifo).unwrap();
        let other = json!({"session_id":"worker-session","cwd":dir,
            "hook_event_name":"UserPromptSubmit"});
        feedback::ingest(
            &dir,
            &instance,
            &AgentKind::Codex,
            &serde_json::to_vec(&other).unwrap(),
        )
        .unwrap();
        std::io::Write::write_all(&mut pipe, &binding).unwrap();
    });
    let outcome = fixture.hook_event("worker", "worker-session", "SessionEnd");
    writer.join().unwrap();
    assert!(outcome.recorded);
    assert!(outcome.forward_error.is_none());
    let events = fixture.events();
    assert_eq!(
        events.last().unwrap()["event"],
        "UserPromptSubmit",
        "the insert happened"
    );
    assert_eq!(fixture.submissions(), 1);
    assert_eq!(
        fixture.last_message_content()["record"]["event"],
        "SessionEnd"
    );
    assert_eq!(
        fixture.last_message_content()["record"],
        events[events.len() - 2]
    );
}

#[test]
fn an_agent_report_rejection_is_never_forwarded_as_a_hook_halt() {
    let fixture = Fixture::new();
    let (dir, instance) = (fixture.dir.path(), &fixture.worker_instance);
    assert!(feedback::report(dir, instance, "other-session", "agent", "progress", "x").is_err());
    let rejected = fixture.events();
    assert_eq!(rejected.last().unwrap()["native"]["from"], "agent-report");
    // Invalid metadata refuses this input independently of the earlier report rejection.
    let wrong = json!({"session_id":"other-session","cwd":"/","hook_event_name":"Stop",
        "turn_id":"PRIVATE\nMETADATA"});
    let outcome = feedback::process_hook_event(
        "codex",
        dir,
        instance,
        &serde_json::to_vec(&wrong).unwrap(),
        &fixture.trace,
    );
    assert!(!outcome.recorded);
    assert!(outcome.forward_error.is_none());
    assert_eq!(fixture.submissions(), 0);
    assert_eq!(fixture.events().len(), rejected.len() + 1);
    assert_eq!(
        fixture.events().last().unwrap()["source"],
        feedback::HOOK_REJECTED
    );
    // Valid native input writes its own session rejection and forwards it.
    assert!(
        !fixture
            .hook_event("worker", "other-session", "Stop")
            .recorded
    );
    assert_eq!(fixture.submissions(), 1);
    let content = fixture.last_message_content();
    assert_eq!(content["record"]["native"]["from"], "native-hook");
    assert_eq!(content["system_halt_notification"], true);
}

#[test]
fn bound_parent_and_child_cwd_session_ends_forward_but_foreign_session_still_halts() {
    let fixture = Fixture::new();
    let child = fixture.dir.path().join("child");
    fs::create_dir(&child).unwrap();
    for (index, cwd) in [fixture.dir.path().parent().unwrap(), child.as_path()]
        .into_iter()
        .enumerate()
    {
        let payload =
            json!({"session_id":"worker-session","cwd":cwd,"hook_event_name":"SessionEnd"});
        let outcome = feedback::process_hook_event(
            "codex",
            fixture.dir.path(),
            &fixture.worker_instance,
            &serde_json::to_vec(&payload).unwrap(),
            &fixture.trace,
        );
        assert!(outcome.recorded);
        assert!(outcome.forward_error.is_none());
        assert_eq!(fixture.submissions(), index + 1);
        let content = fixture.last_message_content();
        assert_eq!(content["record"]["source"], "native-hook");
        assert_eq!(content["record"]["event"], "SessionEnd");
        assert!(content.get("system_halt_notification").is_none());
    }
    let payload = json!({"session_id":"foreign-session","cwd":"/","hook_event_name":"Stop"});
    let outcome = feedback::process_hook_event(
        "codex",
        fixture.dir.path(),
        &fixture.worker_instance,
        &serde_json::to_vec(&payload).unwrap(),
        &fixture.trace,
    );
    assert!(!outcome.recorded);
    assert!(outcome.forward_error.is_none());
    assert_eq!(fixture.submissions(), 3);
    assert_eq!(
        fixture.last_message_content()["record"]["source"],
        feedback::REJECTED
    );
    assert_eq!(
        fixture.last_message_content()["system_halt_notification"],
        true
    );
}

#[test]
fn a_subprocess_forward_failure_is_noted_once_and_reported_on_stderr() {
    let fixture = Fixture::new();
    fixture.set_state("prompt_failure", json!(true));
    let payload = json!({"session_id":"worker-session","cwd":fixture.dir.path(),
        "hook_event_name":"SessionEnd"});
    let output = hook::run(
        "codex",
        fixture.dir.path(),
        &[
            (feedback::INSTANCE_ENV, &fixture.worker_instance),
            ("CREWMOOR_FORWARD_BUDGET_MS", "25000"),
        ],
        Some(&serde_json::to_vec(&payload).unwrap()),
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"{}\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("forward unconfirmed; not resent"),
        "{stderr}"
    );
    let prompts = fs::read_to_string(fixture.binding.config.socket.with_extension("prompts"));
    assert_eq!(prompts.unwrap().lines().count(), 1, "one attempt only");
    let events = fixture.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["source"], feedback::UNCONFIRMED);
    assert_eq!(events[1]["native"]["error"], "submission-unconfirmed");
}

#[test]
fn halt_send_keeps_the_fixed_worker_to_dispatcher_direction() {
    let fixture = Fixture::new();
    let halt = |from: &str, to: &str| crewmoor::message::Message {
        id: "halt-direction-1".into(),
        from: from.into(),
        to: to.into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "halt".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    for (from, to) in [
        ("outsider", "dispatcher"),
        ("dispatcher", "dispatcher"),
        ("dispatcher", "worker"),
        ("worker", "worker"),
    ] {
        let message = halt(from, to);
        let sent =
            crewmoor::message::send_halt_to_dispatcher(&fixture.binding, &message, &fixture.trace);
        assert!(sent.is_err(), "{from} -> {to} must be refused");
    }
    assert_eq!(fixture.submissions(), 0);
    let message = halt("worker", "dispatcher");
    assert!(
        crewmoor::message::send_halt_to_dispatcher(&fixture.binding, &message, &fixture.trace)
            .is_ok()
    );
    assert_eq!(fixture.submissions(), 1);
}

// Controlled callback replay, not a native Agent run. The state/next responses exist
// only in the Rust gh fixture; assignments themselves carry no completion state.
#[test]
fn callback_never_queries_or_delivers_for_open_or_closed_assignments() {
    for state in ["OPEN", "CLOSED"] {
        let fixture = Fixture::new();
        let root = fixture.dir.path();
        let instance = &fixture.dispatcher_instance;
        let assignment = Assignment {
            repo: "musutrade/crewmoor".into(),
            number: 8,
        };
        issue::assign(root, instance, &assignment).unwrap();
        let context_dir = root.join("instances").join(instance);
        // Existing installations may still have this old file; leave it inert and intact.
        let legacy = context_dir.join("dispatcher-binding-ref.json");
        let reference =
            serde_json::to_vec(&json!({"binding":root.join("test-binding.json")})).unwrap();
        fs::write(&legacy, &reference).unwrap();
        let assignment_before = fs::read(context_dir.join(issue::ASSIGNMENT_FILE)).unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_gh-fixture"), bin.join("gh")).unwrap();
        fs::write(root.join("answer-view"), json!({"state":state}).to_string()).unwrap();
        fs::write(
            root.join("answer-list"),
            json!([{"number":21,"title":"next item",
            "body":"fixture", "url":"https://github.com/musutrade/crewmoor/issues/21"}])
            .to_string(),
        )
        .unwrap();
        fs::write(root.join("status"), "0").unwrap();
        // Positive control: the public manual done command reaches this exact executable
        // and decodes its OPEN/CLOSED response, proving the poison path is observable.
        let control = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
            .args(["issue", "done", root.to_str().unwrap(), instance])
            .env("PATH", &bin)
            .env("GH_FIXTURE_DIR", root)
            .output()
            .unwrap();
        assert!(control.status.success(), "{:?}", control);
        let done: Value = serde_json::from_slice(&control.stdout).unwrap();
        assert_eq!(done["closed"], state == "CLOSED");
        let calls = root.join("gh-args");
        assert!(fs::read_to_string(&calls).unwrap().contains("view\n8\n"));
        fs::remove_file(&calls).unwrap();
        // Any subsequent query logs a side effect and fails; PATH contains only this bin.
        fs::write(root.join("status"), "97").unwrap();
        let payload = serde_json::to_vec(&json!({"session_id":"dispatcher-session",
            "cwd":root,"hook_event_name":"Stop"}))
        .unwrap();
        for _ in 0..2 {
            let output = hook::run(
                "codex",
                root,
                &[
                    (feedback::INSTANCE_ENV, instance),
                    ("PATH", bin.to_str().unwrap()),
                    ("GH_FIXTURE_DIR", root.to_str().unwrap()),
                ],
                Some(&payload),
            );
            assert!(output.status.success());
            assert_eq!(output.stdout, b"{}\n");
            assert!(output.stderr.is_empty(), "{:?}", output);
            assert!(!calls.exists(), "{state}: Hook executed gh");
            assert!(
                !fixture
                    .binding
                    .config
                    .socket
                    .with_extension("submitted")
                    .exists()
            );
            assert!(
                !fixture
                    .binding
                    .config
                    .socket
                    .with_extension("prompts")
                    .exists()
            );
            assert!(!context_dir.join("issue-delivered.json").exists());
        }
        assert_eq!(fs::read(legacy).unwrap(), reference);
        assert_eq!(
            fs::read(context_dir.join(issue::ASSIGNMENT_FILE)).unwrap(),
            assignment_before
        );
        assert_eq!(issue::current(root, instance).unwrap(), assignment);
        let events = feedback::show(root, instance).unwrap()["events"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(events.len(), 2);
        let only_stops = events
            .iter()
            .all(|event| event["source"] == "native-hook" && event["event"] == "Stop");
        assert!(only_stops);
        assert_eq!(
            feedback::registered_session(root, &fixture.binding.dispatcher.context)
                .unwrap()
                .as_deref(),
            Some("dispatcher-session")
        );
    }
}

#[test]
fn a_worker_forward_exhausted_at_the_prompt_is_noted_not_submitted() {
    let fixture = Fixture::new();
    fixture.trace.exhaust_at_prompt.set(true);
    let error = fixture
        .hook_event("worker", "worker-session", "SessionEnd")
        .forward_error
        .expect("noted");
    assert!(error.contains("call not started"), "{error}");
    assert!(
        !fixture
            .binding
            .config
            .socket
            .with_extension("prompts")
            .exists()
    );
    let note = fixture.events().last().cloned().unwrap();
    assert_eq!(note["source"], feedback::UNCONFIRMED);
    assert_eq!(note["native"]["error"], "not-submitted");
}

#[test]
fn all_antigravity_stops_are_recorded_locally_without_forwarding() {
    let fixture = Fixture::new_antigravity_worker();

    let not_idle = fixture.antigravity_worker_stop("worker-session", Some(false), Some(false));
    assert!(not_idle.recorded);
    assert!(not_idle.forward_error.is_none());
    assert_eq!(fixture.submissions(), 0);
    assert_eq!(fixture.events().len(), 1);
    assert_eq!(
        fixture.last_event()["native"],
        json!({"fully_idle": false, "continuation_active": false})
    );

    let continuing = fixture.antigravity_worker_stop("worker-session", Some(true), Some(true));
    assert!(continuing.recorded);
    assert!(continuing.forward_error.is_none());
    assert_eq!(fixture.submissions(), 0);
    assert_eq!(fixture.events().len(), 2);

    let idle = fixture.antigravity_worker_stop("worker-session", Some(true), Some(false));
    assert!(idle.recorded);
    assert!(idle.forward_error.is_none());
    assert_eq!(fixture.submissions(), 0, "idle Stop must also stay local");
    assert_eq!(
        fixture.last_event()["native"],
        json!({"fully_idle": true, "continuation_active": false})
    );

    let unspecified = fixture.antigravity_worker_stop("worker-session", None, None);
    assert!(unspecified.recorded);
    assert!(unspecified.forward_error.is_none());
    assert_eq!(
        fixture.submissions(),
        0,
        "unspecified Stop must also stay local"
    );
    assert_eq!(fixture.events().len(), 4);
}

#[test]
fn session_rejected_with_non_idle_stop_still_forwards_as_halt() {
    let fixture = Fixture::new_antigravity_worker();
    let rejected = fixture.antigravity_worker_stop("after-clear", Some(false), Some(true));
    assert!(!rejected.recorded);
    assert!(rejected.forward_error.is_none());
    assert_eq!(
        fixture.submissions(),
        1,
        "session mismatch must still forward as halt even when fully_idle=false"
    );
    let fact = fixture.last_message_content();
    assert_eq!(fact["system_halt_notification"], true);
    assert_eq!(fact["record"]["source"], feedback::REJECTED);
}

fn proc_name(kind: &AgentKind) -> &'static str {
    if *kind == AgentKind::Antigravity {
        "agy"
    } else {
        "codex"
    }
}

fn peer_state(kind: &AgentKind, pane: &str, terminal: &str, session: &str, status: &str) -> Value {
    if *kind == AgentKind::Antigravity {
        json!({
            "agent": "agy",
            "pane_id": pane,
            "terminal_id": terminal,
            "workspace_id": "w1",
            "agent_status": status,
            "screen_detection_skipped": true,
        })
    } else {
        agent(pane, terminal, session)
    }
}

fn run_agy_hook(
    registry: &Path,
    instance: &str,
    flag: Option<&str>,
    payload: &Value,
    budget_ms: u64,
) -> std::process::Output {
    use std::io::Write;
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_crewmoor"));
    cmd.args(["feedback", "hook", "antigravity"]).arg(registry);
    if let Some(flag) = flag {
        cmd.arg(flag);
    }
    let mut child = cmd
        .env(feedback::INSTANCE_ENV, instance)
        .env("CREWMOOR_FORWARD_BUDGET_MS", budget_ms.to_string())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(payload).unwrap())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn prompt_attempts(fixture: &Fixture) -> usize {
    let path = fixture.binding.config.socket.with_extension("prompts");
    fs::read_to_string(path)
        .map(|raw| raw.lines().count())
        .unwrap_or(0)
}

fn instance_events(registry: &Path, instance: &str) -> Vec<Value> {
    feedback::show(registry, instance).unwrap()["events"]
        .as_array()
        .unwrap()
        .clone()
}

fn count_pending_tickets(registry: &Path) -> usize {
    let dir = registry.join(crewmoor::message::antigravity::TICKET_DIRECTORY);
    let entries = match fs::read_dir(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return 0,
        entries => entries.unwrap(),
    };
    entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "pending"))
        .count()
}

#[test]
fn antigravity_worker_pre_invocation_session_switch_forwards_halt_to_dispatcher() {
    let fixture = Fixture::new_antigravity_worker();
    let payload = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "worker-resumed-b",
        "rootConversationId": "worker-resumed-b",
        "lastUserInput": "ordinary prompt on resumed conversation"
    });
    let output = run_agy_hook(
        fixture.dir.path(),
        &fixture.worker_instance,
        Some("--deliver"),
        &payload,
        25_000,
    );
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({})
    );

    let events = fixture.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["source"], feedback::REJECTED);
    assert_eq!(events[0]["event"], "PreInvocation");

    assert_eq!(
        prompt_attempts(&fixture),
        1,
        "dispatcher must receive one halt notification"
    );
    let fact = fixture.last_message_content();
    assert_eq!(fact["system_halt_notification"], true);
    assert_eq!(fact["record"]["source"], feedback::REJECTED);
    assert_eq!(fact["record"]["event"], "PreInvocation");
}

#[test]
fn antigravity_worker_pre_invocation_ticket_switch_forwards_halt_and_refuses() {
    use std::os::unix::fs::DirBuilderExt;
    let fixture = Fixture::new_antigravity_worker();
    let ticket_dir = fixture
        .dir
        .path()
        .join(crewmoor::message::antigravity::TICKET_DIRECTORY);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&ticket_dir)
        .unwrap();
    let token = "c".repeat(32);
    let pending = json!({
        "recipient_instance": fixture.worker_instance,
        "expected_conversation_id": "worker-session",
        "message_id": "first-ticket-worker",
        "envelope": "{\"secret\":\"must-not-leak\"}",
        "created_ms": 1,
        "expires_ms": u64::MAX
    });
    fs::write(
        ticket_dir.join(format!("{token}.pending")),
        serde_json::to_vec(&pending).unwrap(),
    )
    .unwrap();
    let payload = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "worker-resumed-ticket",
        "rootConversationId": "worker-resumed-ticket",
        "lastUserInput": format!("CM-{token}")
    });
    let output = run_agy_hook(
        fixture.dir.path(),
        &fixture.worker_instance,
        Some("--deliver"),
        &payload,
        25_000,
    );
    assert!(output.status.success());
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["terminationBehavior"], "terminate");
    assert!(!reply.to_string().contains("must-not-leak"));
    assert!(ticket_dir.join(format!("{token}.refused")).exists());
    assert_eq!(prompt_attempts(&fixture), 1);
    assert_eq!(
        fixture.last_message_content()["system_halt_notification"],
        true
    );
}

#[test]
fn antigravity_worker_pre_invocation_halt_failure_records_unconfirmed_without_resend() {
    let fixture = Fixture::new_antigravity_worker();
    fixture.set_state("prompt_failure", json!(true));

    let payload = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "worker-resumed-fail",
        "rootConversationId": "worker-resumed-fail",
        "lastUserInput": "ordinary prompt"
    });
    let output = run_agy_hook(
        fixture.dir.path(),
        &fixture.worker_instance,
        Some("--deliver"),
        &payload,
        25_000,
    );
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({})
    );

    let events = fixture.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["source"], feedback::REJECTED);
    assert_eq!(events[1]["source"], feedback::UNCONFIRMED);
    assert_eq!(events[1]["native"]["halt"], true);
    assert_eq!(
        prompt_attempts(&fixture),
        1,
        "failed halt must attempt once and never resend"
    );
}

#[test]
fn antigravity_dispatcher_pre_invocation_rejection_stays_local() {
    let fixture = Fixture::new_antigravity_pair();
    let payload = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "dispatcher-resumed-b",
        "rootConversationId": "dispatcher-resumed-b",
        "lastUserInput": "ordinary prompt on dispatcher"
    });
    let output = run_agy_hook(
        fixture.dir.path(),
        &fixture.dispatcher_instance,
        Some("--deliver"),
        &payload,
        25_000,
    );
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({})
    );

    let events = instance_events(fixture.dir.path(), &fixture.dispatcher_instance);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["source"], feedback::REJECTED);
    assert_eq!(prompt_attempts(&fixture), 0);
}

#[test]
fn antigravity_hook_install_coordinates_outer_timeouts_above_forward_budget() {
    let handler = feedback::install::handler(
        &AgentKind::Antigravity,
        Path::new("/registry"),
        Path::new("/bin/crewmoor"),
    );
    let doc =
        feedback::install::edit(&json!({}), &AgentKind::Antigravity, "install", &handler).unwrap();
    let block = &doc["crewmoor-feedback-v1"];
    for event in ["SessionStart", "Stop", "PreInvocation"] {
        assert_eq!(
            block[event][0]["timeout"], 10,
            "{event} outer timeout must exceed 8s internal forward budget"
        );
    }
}

struct CoreAgyPair {
    dir: tempfile::TempDir,
    socket: std::path::PathBuf,
    worker_instance: String,
    sends: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    children: Vec<std::process::Child>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CoreAgyPair {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("core.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let children = vec![spawn_hold(dir.path()), spawn_hold(dir.path())];
        let dispatcher = register_agent(
            dir.path(),
            "dispatcher",
            AgentKind::Antigravity,
            "dispatcher-session",
        );
        let worker = register_agent(
            dir.path(),
            "worker",
            AgentKind::Antigravity,
            "worker-session",
        );
        let mut config = Config {
            runtime: Runtime::Core,
            host_spec: Some(crewmoor::host::spec::HostMessageConfig::HerdrCore {
                core_id: Some("test-core".into()),
                core_version: Some("0.1.15".into()),
            }),
            runtime_binary: "/bin/false".into(),
            socket: socket.clone(),
            feedback_registry: dir.path().into(),
            worker_constraint: None,
            team_config: None,
            dispatcher: Peer {
                instance: dispatcher,
                handle: "t0".into(),
                agent_executable: Some(env!("CARGO_BIN_EXE_transport-fixture").into()),
                launch: None,
            },
            worker: Peer {
                instance: worker.clone(),
                handle: "t1".into(),
                agent_executable: Some(env!("CARGO_BIN_EXE_transport-fixture").into()),
                launch: None,
            },
        };
        running_team::configure(&mut config, "hook-forward-test", "dispatcher", "worker");
        let state = json!({
            "t0": core_terminal(dir.path(), "t0", children[0].id(), "idle"),
            "t1": core_terminal(dir.path(), "t1", children[1].id(), "working"),
        });
        let sends = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sends_thread = std::sync::Arc::clone(&sends);
        let thread = std::thread::spawn(move || serve_core_agy(listener, &state, &sends_thread));
        let binding = Binding::bind(config, &Native).unwrap();
        let binding_path = dir.path().join("test-binding.json");
        fs::write(&binding_path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
        feedback::write_binding_ref(dir.path(), &worker, &binding_path).unwrap();
        Self {
            dir,
            socket,
            worker_instance: worker,
            sends,
            children,
            thread: Some(thread),
        }
    }

    fn sends(&self) -> Vec<String> {
        self.sends.lock().unwrap().clone()
    }
}

impl Drop for CoreAgyPair {
    fn drop(&mut self) {
        use std::io::Write;
        let mut stream = std::os::unix::net::UnixStream::connect(&self.socket).unwrap();
        stream
            .write_all(b"{\"method\":\"fixture.stop\"}\n")
            .unwrap();
        self.thread.take().unwrap().join().unwrap();
        for child in &mut self.children {
            drop(child.stdin.take());
            child.wait().unwrap();
        }
    }
}

fn spawn_hold(cwd: &Path) -> std::process::Child {
    use std::{
        io::Read,
        process::{Command, Stdio},
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_transport-fixture"))
        .arg("hold")
        .env("CREWMOOR_TRANSPORT_HANDSHAKE", "1")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut marker = [0; 2];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut marker)
        .unwrap();
    assert_eq!(&marker, b"R\n");
    child
}

fn core_terminal(cwd: &Path, address: &str, pid: u32, status: &str) -> Value {
    json!({
        "address": address,
        "argv": [env!("CARGO_BIN_EXE_transport-fixture"), "hold"],
        "cwd": cwd,
        "pid": pid,
        "created_ms": 1,
        "labels": {},
        "state": "live",
        "screen": "exact",
        "cols": 80,
        "rows": 24,
        "reported": true,
        "status": {"app": "agy", "state": status}
    })
}

fn serve_core_agy(listener: UnixListener, state: &Value, sends: &std::sync::Mutex<Vec<String>>) {
    use std::io::{BufRead, BufReader, Write};
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        if request["method"] == "fixture.stop" {
            break;
        }
        let response = core_agy_response(&request, state, sends);
        stream
            .write_all(format!("{response}\n").as_bytes())
            .unwrap();
    }
}

fn core_agy_response(
    request: &Value,
    state: &Value,
    sends: &std::sync::Mutex<Vec<String>>,
) -> Value {
    let result = match request["method"].as_str().unwrap() {
        "server.status" => json!({
            "core": {"id": "test-core", "name": "fixture"},
            "version": "0.1.15",
            "pid": std::process::id(),
            "uptime_ms": 0,
            "holders": [],
            "live": 2,
            "finished": 0
        }),
        "terminal.get" => state[request["params"]["terminal"].as_str().unwrap()].clone(),
        "terminal.send" => {
            sends
                .lock()
                .unwrap()
                .push(request["params"]["text"].as_str().unwrap().to_owned());
            json!({"turn": 0, "status": null, "started": null})
        }
        _ => panic!("unexpected core method"),
    };
    json!({"jsonrpc": "2.0", "id": 1, "result": result})
}

#[test]
fn antigravity_worker_session_start_halt_to_unclaiming_agy_dispatcher_finishes_cleanly() {
    // Use an in-process core socket so parallel llvm-cov does not starve the 3s budget
    // across multiple coverage-instrumented fixture CLI spawns before agent prompt finishes.
    let fixture = CoreAgyPair::new();
    // Normal SessionStart for the bound session stays fast and local.
    let normal = json!({
        "hookEventName": "SessionStart",
        "conversationId": "worker-session",
        "cwd": fixture.dir.path()
    });
    let ok = run_agy_hook(
        fixture.dir.path(),
        &fixture.worker_instance,
        None,
        &normal,
        1_200,
    );
    assert!(ok.status.success());
    assert_eq!(String::from_utf8_lossy(&ok.stdout), "{}\n");
    assert!(fixture.sends().is_empty());

    // Switched root SessionStart forwards halt to idle agy dispatcher that never claims:
    // submits one CM ticket, completes inside the outer 10s timeout, revokes the ticket,
    // notes unconfirmed, and replies {}.
    let switched = json!({
        "hookEventName": "SessionStart",
        "conversationId": "worker-switched-root",
        "rootConversationId": "worker-switched-root",
        "cwd": fixture.dir.path()
    });
    let started = std::time::Instant::now();
    let halt = run_agy_hook(
        fixture.dir.path(),
        &fixture.worker_instance,
        None,
        &switched,
        3_000,
    );
    let elapsed = started.elapsed();
    assert!(halt.status.success());
    assert_eq!(String::from_utf8_lossy(&halt.stdout), "{}\n");
    assert!(
        elapsed < Duration::from_secs(9),
        "SessionStart halt must finish inside 10s outer timeout, took {elapsed:?}"
    );
    let sends = fixture.sends();
    assert_eq!(
        sends.len(),
        1,
        "SessionStart halt must actually submit once to dispatcher"
    );
    let token = sends[0]
        .strip_prefix("CM-")
        .expect("halt submission to agy dispatcher must be a CM ticket");
    let pending_path = fixture
        .dir
        .path()
        .join(crewmoor::message::antigravity::TICKET_DIRECTORY)
        .join(format!("{token}.pending"));
    assert!(
        !pending_path.exists(),
        "submitted halt ticket must be revoked"
    );
    assert_eq!(
        count_pending_tickets(fixture.dir.path()),
        0,
        "no unclaimed pending tickets may remain"
    );
    let events = instance_events(fixture.dir.path(), &fixture.worker_instance);
    let has_rejected = events.iter().any(|e| e["source"] == feedback::REJECTED);
    assert!(has_rejected, "expected session-rejected record");
    let unconfirmed = events
        .iter()
        .find(|e| e["source"] == feedback::UNCONFIRMED)
        .expect("expected native-hook-unconfirmed record");
    assert_eq!(unconfirmed["native"]["halt"], true);
}

#[test]
fn antigravity_session_start_caps_oversized_forward_budget_below_outer_timeout() {
    // Use an in-process core socket so the 6s bounded claim window and 8s budget cap are
    // measured without seconds of parallel llvm-cov fixture CLI spawn/profraw contention.
    let fixture = CoreAgyPair::new();
    let switched = json!({
        "hookEventName": "SessionStart",
        "conversationId": "worker-switched-capped",
        "rootConversationId": "worker-switched-capped",
        "cwd": fixture.dir.path()
    });
    let started = std::time::Instant::now();
    let halt = run_agy_hook(
        fixture.dir.path(),
        &fixture.worker_instance,
        None,
        &switched,
        25_000,
    );
    let elapsed = started.elapsed();
    assert!(halt.status.success());
    assert_eq!(String::from_utf8_lossy(&halt.stdout), "{}\n");
    assert!(
        elapsed < Duration::from_secs(9),
        "oversized CREWMOOR_FORWARD_BUDGET_MS must be capped inside 10s outer timeout, took {elapsed:?}"
    );
    assert_eq!(fixture.sends().len(), 1);
    assert_eq!(count_pending_tickets(fixture.dir.path()), 0);
}

fn assert_system_notice_kind(text: &str, fact: &Value) {
    if fact["system_halt_notification"] == true {
        assert!(text.contains("停派（会话变化）"), "{text}");
        assert!(text.contains("原绑定已保留"), "{text}");
    } else {
        assert!(fact.get("system_halt_notification").is_none());
        assert!(text.contains("会话结束"), "{text}");
    }
}

fn render_system_sample(event: &str, fact: Value) -> String {
    let msg = crewmoor::message::Message {
        id: format!("sys-{event}"),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: event.into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let envelope = crewmoor::message::Envelope {
        team: "demo",
        recipient_constraints: String::new(),
        feedback_view: Some(crewmoor::message::FeedbackView { version: 1, fact }),
        message: &msg,
    };
    envelope.render().unwrap()
}

#[test]
fn system_notice_distinguishes_halt_session_end_and_opencode_permission_and_form() {
    let halt = render_system_sample(
        "Stop",
        json!({
            "feedback_instance": "inst-1",
            "agent": "codex",
            "system_halt_notification": true,
            "record": {
                "received_ms": 1,
                "source": "session-rejected",
                "event": "Stop",
                "native_session_id": "new-s",
                "native": {"associated_session": "old-s", "source": "clear"}
            }
        }),
    );
    assert!(halt.starts_with("【CrewMoor 系统通知】worker → dispatcher · 停派（会话变化）\n"));
    assert!(halt.contains("停派角色：worker"));
    assert!(halt.contains("old-s → new-s"));
    assert!(halt.contains("原绑定已保留"));
    assert!(!halt.contains("── 角色约束 ──"));

    let perm = render_system_sample(
        "permission.asked",
        json!({
            "feedback_instance": "inst-2",
            "agent": "opencode",
            "record": {
                "received_ms": 2,
                "source": "native-opencode",
                "event": "permission.asked",
                "native_session_id": "ses_A",
                "native": {"data": {"id": "perm_1", "action": "edit"}}
            }
        }),
    );
    assert!(perm.starts_with("【CrewMoor 系统通知】worker → dispatcher · OpenCode 权限请求\n"));
    assert!(perm.contains("\"perm_1\""));
    assert!(!perm.contains("── 角色约束 ──"));

    let form = render_system_sample(
        "form.created",
        json!({
            "feedback_instance": "inst-2",
            "agent": "opencode",
            "record": {
                "received_ms": 3,
                "source": "native-opencode",
                "event": "form.created",
                "native_session_id": "ses_A",
                "native": {"data": {"form": {"id": "form_1", "title": "Confirm"}}}
            }
        }),
    );
    assert!(form.starts_with("【CrewMoor 系统通知】worker → dispatcher · OpenCode 表单请求\n"));
    assert!(form.contains("\"form_1\""));
    assert!(!form.contains("── 角色约束 ──"));
}

#[test]
fn opencode_replied_and_cancelled_events_show_actual_status_not_pending_requests() {
    let cases = [
        ("permission.replied", "OpenCode 权限已答复", "perm_2"),
        ("form.replied", "OpenCode 表单已答复", "form_2"),
        ("form.cancelled", "OpenCode 表单已取消", "form_3"),
    ];
    for (event, expected_title, item_id) in cases {
        let rendered = render_system_sample(
            event,
            json!({
                "feedback_instance": "inst-2",
                "agent": "opencode",
                "record": {
                    "received_ms": 4,
                    "source": "native-opencode",
                    "event": event,
                    "native_session_id": "ses_A",
                    "native": {"data": {"id": item_id}}
                }
            }),
        );
        let expected_prefix =
            format!("【CrewMoor 系统通知】worker → dispatcher · {expected_title}\n");
        assert!(rendered.starts_with(&expected_prefix), "{rendered}");
        assert!(rendered.contains("仅作状态通知"), "{rendered}");
        assert!(!rendered.contains("需人工或调度介入"), "{rendered}");
        assert!(!rendered.contains("── 角色约束 ──"), "{rendered}");
        assert_eq!(rendered.matches("\n事实：").count(), 1, "{rendered}");
        assert!(rendered.contains(item_id), "{rendered}");
    }
}
