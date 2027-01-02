//! Antigravity ticket delivery through `<feedback_registry>/agy-tickets/` (Issue #78 §3).
//! Synthetic Herdr/core boundaries only; short injected windows replace real 10s turns.
#[path = "support/agents.rs"]
mod agents;
#[path = "support/agy_hook.rs"]
mod agy_hook;
#[path = "support/running_team.rs"]
mod running_team;
use crewmoor::{
    config::{AgentKind, Runtime},
    feedback::{self, Evidence, Registration},
    message::{self, Binding, Bounded, Config, Message, Native, Peer, Transport, antigravity},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    time::Duration,
};

const CONVERSATION: &str = "dispatcher-session";

/// Native calls with injected claim window and ticket lifetime.
struct Clock {
    window: Duration,
    ttl: Duration,
}
impl Clock {
    fn new(window_ms: u64, ttl_ms: u64) -> Self {
        Self {
            window: Duration::from_millis(window_ms),
            ttl: Duration::from_millis(ttl_ms),
        }
    }
}
impl Transport for Clock {
    fn call(&self, config: &Config, args: &[String]) -> crewmoor::Result<Value> {
        Native.call(config, args)
    }
    fn claim_window(&self) -> Duration {
        self.window
    }
    fn ticket_ttl(&self) -> Duration {
        self.ttl
    }
}

#[derive(Debug)]
struct Sent {
    transport: &'static str,
    envelope: String,
}

/// TUI pair: the dispatcher is the Antigravity receiver, the worker a Codex sender.
struct Fixture {
    dir: tempfile::TempDir,
    _socket: UnixListener,
    _agents: agents::Agents,
    binding: Binding,
    worker: String,
}
impl Fixture {
    /// Herdr reports `status` with full hook authority, i.e. a native report.
    fn new(status: &str) -> Self {
        Self::reporting(status, true)
    }
    /// Herdr's `status` comes from screen detection only.
    fn screen(status: &str) -> Self {
        Self::reporting(status, false)
    }
    fn reporting(status: &str, native: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let dispatcher = register(
            dir.path(),
            "dispatcher",
            AgentKind::Antigravity,
            CONVERSATION,
        );
        let worker = register(dir.path(), "worker", AgentKind::Codex, "worker-session");
        let mut config = Config {
            runtime: Runtime::Tui,
            host_spec: None,
            runtime_binary: env!("CARGO_BIN_EXE_transport-fixture").into(),
            socket: socket.clone(),
            feedback_registry: dir.path().into(),
            worker_constraint: None,
            team_config: None,
            dispatcher: Peer {
                instance: dispatcher,
                handle: "w1:p1".into(),
                agent_executable: Some(agents::EXECUTABLE.into()),
                launch: None,
            },
            worker: Peer {
                instance: worker.clone(),
                handle: "w1:p2".into(),
                agent_executable: Some(agents::EXECUTABLE.into()),
                launch: None,
            },
        };
        running_team::configure(&mut config, "agy-ticket-test", "dispatcher", "worker");
        let spawned = agents::Agents::spawn(dir.path(), &[("w1:p1", "agy"), ("w1:p2", "codex")]);
        let state = json!({
            "w1:p1": {"agent":"agy","pane_id":"w1:p1","terminal_id":"one","workspace_id":"w1",
                "agent_status":status,"screen_detection_skipped":native},
            "w1:p2": {"agent":"codex","pane_id":"w1:p2","terminal_id":"two","workspace_id":"w1",
                "agent_session":{"kind":"id","value":"worker-session"},"agent_status":"working"},
            "processes": spawned.processes(),
        });
        fs::write(socket.with_extension("json"), state.to_string()).unwrap();
        let binding = Binding::bind(config, &Native).unwrap();
        Self {
            dir,
            _socket: listener,
            _agents: spawned,
            binding,
            worker,
        }
    }
    fn send(&self, id: &str, transport: &impl Transport) -> crewmoor::Result<Sent> {
        let message = request(id);
        let receipt = message::send(&self.binding, &message, transport)?;
        Ok(Sent {
            transport: receipt.transport,
            envelope: receipt.envelope.render().unwrap(),
        })
    }
    fn registry(&self) -> &Path {
        self.dir.path()
    }
    fn tickets(&self) -> PathBuf {
        self.registry().join(antigravity::TICKET_DIRECTORY)
    }
    fn instance(&self) -> &str {
        &self.binding.dispatcher.context.instance
    }
    fn set(&self, key: &str, value: Value) {
        let path = self.binding.config.socket.with_extension("json");
        let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        state[key] = value;
        fs::write(path, state.to_string()).unwrap();
    }
    fn last_ticket(&self) -> String {
        let path = self.binding.config.socket.with_extension("submitted");
        let sent: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        sent["args"][4].as_str().unwrap().to_owned()
    }
    fn claim(&self, conversation: &str, prompt: &str) -> Value {
        agy_hook::callback(self.registry(), self.instance(), conversation, prompt)
    }
    fn files(&self, ticket: &str, kind: &str) -> PathBuf {
        let token = ticket.strip_prefix("CM-").unwrap();
        self.tickets().join(format!("{token}.{kind}"))
    }
}

fn register(dir: &Path, role: &str, agent: AgentKind, session: &str) -> String {
    feedback::register(
        dir,
        Registration {
            team: "agy-ticket-test".into(),
            role: role.into(),
            task: "issue-78".into(),
            cwd: dir.into(),
            agent,
            agent_version: Some("synthetic".into()),
            evidence: Evidence::Synthetic,
            native_session_id: Some(session.into()),
        },
    )
    .unwrap()
    .instance
}

fn request(id: &str) -> Message {
    Message {
        id: id.into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: format!("synthetic business body {id}"),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    }
}

fn terminated(output: &Value) {
    assert_eq!(output["terminationBehavior"], "terminate");
    assert!(output["injectSteps"][0]["userMessage"].is_null());
    assert!(!output.to_string().contains("synthetic business body"));
}

fn envelopes(output: &Value) -> Vec<String> {
    output["injectSteps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["userMessage"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn private_tmp_isolated_delivery_uses_only_the_registry_ticket_directory() {
    let fixture = Fixture::new("idle");
    let transport = agy_hook::HookTransport::new(fixture.instance(), CONVERSATION);
    let receipt = fixture.send("isolated-1", &transport).unwrap();
    assert_eq!(receipt.transport, "hook-injected");
    let output = transport.reply.take().unwrap();
    assert_eq!(envelopes(&output), [receipt.envelope]);
    let ticket = transport.ticket.take().unwrap();
    let token = ticket.strip_prefix("CM-").unwrap();
    // Nothing is exchanged through a `/tmp` path a sandboxed sender could not share.
    assert!(
        !Path::new("/tmp")
            .join(format!("crewmoor-agy-{token}"))
            .exists()
    );
    let mode = fs::metadata(fixture.tickets())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
    let injected = fixture.files(&ticket, "injected");
    assert_eq!(
        fs::metadata(&injected).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let record: Value = serde_json::from_slice(&fs::read(injected).unwrap()).unwrap();
    assert_eq!(record["recipient_instance"], fixture.instance());
    assert_eq!(record["expected_conversation_id"], CONVERSATION);
    assert_eq!(record["message_id"], "isolated-1");
    assert!(record["expires_ms"].as_u64() > record["created_ms"].as_u64());
    assert!(!fixture.files(&ticket, "pending").exists());
    assert!(!fixture.files(&ticket, "claimed").exists());
    assert!(!fixture.files(&ticket, "sock").exists());
    // At most once: the same ticket again terminates instead of reaching the model.
    terminated(&fixture.claim(CONVERSATION, &ticket));
}

#[test]
fn coalesced_ticket_lines_are_claimed_in_order_and_injected_together() {
    let fixture = Fixture::new("working");
    let clock = Clock::new(30, 600_000);
    let first = fixture.send("batch-1", &clock).unwrap();
    let a = fixture.last_ticket();
    let second = fixture.send("batch-2", &clock).unwrap();
    let b = fixture.last_ticket();
    assert_eq!(first.transport, "ticket-queued");
    assert_eq!(second.transport, "ticket-queued");
    let output = fixture.claim(CONVERSATION, &format!("{a}\n{b}"));
    assert!(output.get("terminationBehavior").is_none());
    assert_eq!(envelopes(&output), [first.envelope, second.envelope]);
    assert!(fixture.files(&a, "injected").exists());
    assert!(fixture.files(&b, "injected").exists());
    terminated(&fixture.claim(CONVERSATION, &format!("{b}\r\n  {a}  \n")));
}

#[test]
fn expired_or_unknown_tickets_terminate_and_never_leak_to_the_model() {
    let fixture = Fixture::new("working");
    let expired = fixture.send("expired-1", &Clock::new(10, 600_000));
    assert_eq!(expired.unwrap().transport, "ticket-queued");
    let stale = fixture.last_ticket();
    expire_ticket(&fixture, &stale);
    terminated(&fixture.claim(CONVERSATION, &stale));
    assert!(!fixture.files(&stale, "pending").exists());
    let unknown = format!("CM-{}", "0".repeat(32));
    terminated(&fixture.claim(CONVERSATION, &unknown));
    terminated(&fixture.claim(CONVERSATION, &format!("{stale}\n{unknown}")));
    // A live ticket coalesced with dead ones is injected alone; the dead text is dropped.
    let live = fixture.send("live-1", &Clock::new(10, 600_000));
    let live = live.unwrap();
    let ticket = fixture.last_ticket();
    let output = fixture.claim(CONVERSATION, &format!("{stale}\n{ticket}\n{unknown}"));
    assert_eq!(envelopes(&output), [live.envelope]);
    assert!(!output.to_string().contains("CM-"));
    // Ordinary text, even with a ticket inside it, stays a normal prompt.
    assert_eq!(
        fixture.claim(CONVERSATION, &format!("please see {unknown}")),
        json!({})
    );
}

#[test]
fn a_changed_conversation_refuses_the_whole_batch() {
    let fixture = Fixture::new("working");
    let clock = Clock::new(10, 600_000);
    fixture.send("refused-1", &clock).unwrap();
    let a = fixture.last_ticket();
    fixture.send("refused-2", &clock).unwrap();
    let b = fixture.last_ticket();
    terminated(&fixture.claim("switched-conversation", &format!("{a}\n{b}")));
    assert!(fixture.files(&a, "refused").exists());
    assert!(fixture.files(&b, "refused").exists());
    terminated(&fixture.claim(CONVERSATION, &a));
}

#[test]
fn working_receiver_keeps_the_ticket_past_the_window_until_its_turn_ends() {
    let fixture = Fixture::new("working");
    let receipt = fixture.send("queued-1", &Clock::new(50, 600_000)).unwrap();
    assert_eq!(receipt.transport, "ticket-queued");
    let ticket = fixture.last_ticket();
    assert!(fixture.files(&ticket, "pending").exists());
    assert!(!fixture.files(&ticket, "sock").exists());
    // The synthetic turn outlives the sender's window; Auto-flush then fires PreInvocation.
    std::thread::sleep(Duration::from_millis(100));
    let output = fixture.claim(CONVERSATION, &ticket);
    assert_eq!(envelopes(&output), [receipt.envelope]);
    assert!(fixture.files(&ticket, "injected").exists());
    assert_eq!(
        antigravity::revoke_instance(fixture.registry(), fixture.instance()).unwrap(),
        0
    );
}

#[test]
fn session_end_hook_forward_accepts_a_queued_ticket() {
    let fixture = Fixture::new("working");
    let path = fixture.registry().join("binding.json");
    fs::write(&path, serde_json::to_vec(&fixture.binding).unwrap()).unwrap();
    feedback::write_binding_ref(fixture.registry(), &fixture.worker, &path).unwrap();
    // Stop stays local-only and creates no Antigravity ticket.
    let stop_payload = json!({"session_id":"worker-session","cwd":fixture.registry(),
        "hook_event_name":"Stop"});
    let stop_outcome = feedback::process_hook_event(
        "codex",
        fixture.registry(),
        &fixture.worker,
        &serde_json::to_vec(&stop_payload).unwrap(),
        &Clock::new(30, 600_000),
    );
    assert!(stop_outcome.recorded);
    assert!(stop_outcome.forward_error.is_none());
    assert!(
        !fixture
            .binding
            .config
            .socket
            .with_extension("submitted")
            .exists()
    );
    // SessionEnd forwards through a queued ticket.
    let payload = json!({"session_id":"worker-session","cwd":fixture.registry(),
        "hook_event_name":"SessionEnd"});
    let outcome = feedback::process_hook_event(
        "codex",
        fixture.registry(),
        &fixture.worker,
        &serde_json::to_vec(&payload).unwrap(),
        &Clock::new(30, 600_000),
    );
    assert!(outcome.recorded);
    assert!(
        outcome.forward_error.is_none(),
        "{:?}",
        outcome.forward_error
    );
    let ticket = fixture.last_ticket();
    let output = fixture.claim(CONVERSATION, &ticket);
    let delivered = &envelopes(&output)[0];
    assert!(delivered.starts_with("【CrewMoor 系统通知】worker → dispatcher · 会话结束\n"));
    assert!(!delivered.contains("── 角色约束 ──"));
    let fact_line = delivered
        .lines()
        .last()
        .unwrap()
        .strip_prefix("事实：")
        .unwrap();
    let fact: Value = serde_json::from_str(fact_line).unwrap();
    assert_eq!(fact["record"]["event"], "SessionEnd");
    // The forward claim wait is capped at 6 s and never outruns the remaining forwarding budget.
    let generous = Bounded::new(Duration::from_secs(8));
    assert_eq!(generous.claim_window(), Duration::from_secs(6));
    let spent = Bounded::new(Duration::ZERO);
    assert_eq!(spent.claim_window(), Duration::ZERO);
}

#[test]
fn idle_receiver_timeout_revokes_the_ticket_so_a_late_hook_cannot_release_it() {
    let fixture = Fixture::new("idle");
    let error = fixture
        .send("idle-1", &Clock::new(30, 600_000))
        .unwrap_err()
        .to_string();
    assert!(error.contains("did not claim the ticket"), "{error}");
    assert!(error.contains("task not released"));
    let ticket = fixture.last_ticket();
    assert!(!fixture.files(&ticket, "pending").exists());
    assert!(!fixture.files(&ticket, "claimed").exists());
    assert!(!fixture.files(&ticket, "injected").exists());
    terminated(&fixture.claim(CONVERSATION, &ticket));
    assert!(!fixture.files(&ticket, "claimed").exists());
    assert!(!fixture.files(&ticket, "injected").exists());
}

#[test]
fn failed_submission_withdraws_the_ticket_before_returning() {
    let fixture = Fixture::new("working");
    fixture.set("prompt_failure", json!("agent_blocked"));
    let error = fixture
        .send("failed-1", &Clock::new(30, 600_000))
        .unwrap_err()
        .to_string();
    assert!(
        !error.starts_with(message::SUBMISSION_UNCONFIRMED),
        "{error}"
    );
    assert!(error.contains("task not released"), "{error}");
    let ticket = fixture.last_ticket();
    assert!(!fixture.files(&ticket, "pending").exists());
    terminated(&fixture.claim(CONVERSATION, &ticket));
}

#[test]
fn team_stop_revocation_withdraws_only_unclaimed_tickets_of_that_instance() {
    let fixture = Fixture::new("working");
    let clock = Clock::new(10, 600_000);
    fixture.send("stop-1", &clock).unwrap();
    let ticket = fixture.last_ticket();
    let revoked = antigravity::revoke_instance(fixture.registry(), fixture.instance()).unwrap();
    assert_eq!(revoked, 1);
    terminated(&fixture.claim(CONVERSATION, &ticket));
}

#[test]
fn screen_detected_working_without_native_facts_is_unknown_and_revoked() {
    let fixture = Fixture::screen("working");
    let error = fixture
        .send("screen-1", &Clock::new(30, 600_000))
        .unwrap_err()
        .to_string();
    assert!(error.contains("no native report"), "{error}");
    assert!(error.contains("task not released"));
    let ticket = fixture.last_ticket();
    assert!(!fixture.files(&ticket, "pending").exists());
}

#[test]
fn native_pre_invocation_newer_than_stop_queues_and_a_later_stop_revokes() {
    let fixture = Fixture::screen("idle");
    // The receiver's own PreInvocation Hook reports a turn start for the bound conversation.
    assert_eq!(
        fixture.claim(CONVERSATION, "ordinary human prompt"),
        json!({})
    );
    let queued = fixture.send("native-1", &Clock::new(30, 600_000)).unwrap();
    assert_eq!(queued.transport, "ticket-queued");
    let ticket = fixture.last_ticket();
    assert!(fixture.files(&ticket, "pending").exists());
    // A non-idle Stop does NOT mark the receiver idle: a queued ticket stays pending.
    std::thread::sleep(Duration::from_millis(5));
    let non_idle = json!({"conversationId":CONVERSATION,"cwd":fixture.registry().canonicalize().unwrap(),
        "hookEventName":"Stop","fullyIdle":false,"continuationActive":true});
    let outcome = feedback::process_hook_event(
        "antigravity",
        fixture.registry(),
        fixture.instance(),
        &serde_json::to_vec(&non_idle).unwrap(),
        &Native,
    );
    assert!(outcome.recorded);
    let still_queued = fixture
        .send("native-non-idle", &Clock::new(30, 600_000))
        .unwrap();
    assert_eq!(still_queued.transport, "ticket-queued");
    // Its idle Stop Hook then reports the turn ended: the receiver is no longer working.
    std::thread::sleep(Duration::from_millis(5));
    let stop = json!({"conversationId":CONVERSATION,"cwd":fixture.registry().canonicalize().unwrap(),
        "hookEventName":"Stop","fullyIdle":true});
    let outcome = feedback::process_hook_event(
        "antigravity",
        fixture.registry(),
        fixture.instance(),
        &serde_json::to_vec(&stop).unwrap(),
        &Native,
    );
    assert!(outcome.recorded);
    let error = fixture
        .send("native-2", &Clock::new(30, 600_000))
        .unwrap_err()
        .to_string();
    assert!(error.contains("task not released"), "{error}");
    // A claim of the earlier queued ticket is itself a turn start.
    let output = fixture.claim(CONVERSATION, &ticket);
    assert_eq!(envelopes(&output), [queued.envelope]);
    let next = fixture.send("native-3", &Clock::new(30, 600_000)).unwrap();
    assert_eq!(next.transport, "ticket-queued");
}

#[test]
fn bounded_claim_window_never_exceeds_remaining_budget_or_cap() {
    let short = Bounded::new(Duration::from_millis(200));
    assert!(short.claim_window() <= Duration::from_millis(200));
    assert!(!short.claim_window().is_zero());
    let long = Bounded::new(Duration::from_secs(12));
    assert_eq!(long.claim_window(), Duration::from_secs(6));
    let expired = Bounded::new(Duration::ZERO);
    assert_eq!(expired.claim_window(), Duration::ZERO);
}

fn subagent_callback(registry: &Path, instance: &str, input: &Value) -> Value {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut process = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["feedback", "hook", "antigravity"])
        .arg(registry)
        .arg("--deliver")
        .env(feedback::INSTANCE_ENV, instance)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(input).unwrap())
        .unwrap();
    let output = process.wait_with_output().unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn antigravity_subagent_pre_invocation_never_halts_or_claims_root_tickets() {
    let fixture = Fixture::screen("idle");
    // Root turn starts normally.
    assert_eq!(fixture.claim(CONVERSATION, "root prompt"), json!({}));
    // Subagent non-ticket PreInvocation via parentConversationId is ignored cleanly.
    let subagent_by_parent = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "subagent-conv-1",
        "parentConversationId": CONVERSATION,
        "lastUserInput": "research issue 697"
    });
    assert_eq!(
        subagent_callback(fixture.registry(), fixture.instance(), &subagent_by_parent),
        json!({})
    );
    // Subagent non-ticket PreInvocation via rootConversationId != conversationId is also ignored.
    let subagent_by_root = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "subagent-conv-2",
        "rootConversationId": CONVERSATION,
        "lastUserInput": "research issue 698"
    });
    assert_eq!(
        subagent_callback(fixture.registry(), fixture.instance(), &subagent_by_root),
        json!({})
    );
    // Neither subagent invocation halted the root role or overwrote agy-invocation.json.
    feedback::require_unchanged(fixture.registry(), &fixture.binding.dispatcher.context).unwrap();
    let queued = fixture
        .send("subagent-safe-1", &Clock::new(30, 600_000))
        .unwrap();
    assert_eq!(queued.transport, "ticket-queued");
    let ticket = fixture.last_ticket();
    // Subagent must still never claim a root ticket.
    let subagent_ticket = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "subagent-conv-1",
        "parentConversationId": CONVERSATION,
        "rootConversationId": CONVERSATION,
        "lastUserInput": ticket
    });
    let refused = subagent_callback(fixture.registry(), fixture.instance(), &subagent_ticket);
    terminated(&refused);
    assert!(fixture.files(&ticket, "refused").exists());
    // A genuine root conversation switch (no parentConversationId, root == conversationId) still halts.
    let switched_root = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "new-root-conv",
        "rootConversationId": "new-root-conv",
        "lastUserInput": "after /new"
    });
    assert_eq!(
        subagent_callback(fixture.registry(), fixture.instance(), &switched_root),
        json!({})
    );
    assert!(
        feedback::require_unchanged(fixture.registry(), &fixture.binding.dispatcher.context)
            .is_err()
    );
}

#[test]
fn stale_terminated_ticket_allows_followup_wakeups_without_looping() {
    let fixture = Fixture::new("working");
    assert_eq!(Native.ticket_ttl(), Duration::from_secs(24 * 60 * 60));
    let expired = fixture
        .send("loop-expired-1", &Clock::new(10, 600_000))
        .unwrap();
    assert_eq!(expired.transport, "ticket-queued");
    let stale = fixture.last_ticket();
    expire_ticket(&fixture, &stale);

    // Initial arrival of the expired ticket terminates once.
    terminated(&fixture.claim(CONVERSATION, &stale));

    // Subsequent <SYSTEM_MESSAGE> wakeups reuse the same stale lastUserInput:
    // they must pass through cleanly instead of terminating in a spin loop.
    assert_eq!(fixture.claim(CONVERSATION, &stale), json!({}));
    assert_eq!(fixture.claim(CONVERSATION, &stale), json!({}));

    // A subagent still cannot bypass with the same stale ticket.
    let subagent_stale = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "subagent-conv-stale",
        "parentConversationId": CONVERSATION,
        "lastUserInput": stale
    });
    terminated(&subagent_callback(
        fixture.registry(),
        fixture.instance(),
        &subagent_stale,
    ));

    // Mid-turn follow-up calls (invocationNum > 0) also pass through on a dead ticket.
    let mid_turn = json!({
        "hookEventName": "PreInvocation",
        "conversationId": CONVERSATION,
        "lastUserInput": format!("CM-{}", "f".repeat(32)),
        "invocationNum": 1
    });
    assert_eq!(
        subagent_callback(fixture.registry(), fixture.instance(), &mid_turn),
        json!({})
    );

    // An ordinary prompt clears the terminated-batch marker, so a fresh arrival terminates once.
    assert_eq!(fixture.claim(CONVERSATION, "ordinary prompt"), json!({}));
    terminated(&fixture.claim(CONVERSATION, &stale));
    assert_eq!(fixture.claim(CONVERSATION, &stale), json!({}));

    // Claiming a new ticket also clears the terminated-batch marker.
    let live = fixture
        .send("loop-live-1", &Clock::new(10, 600_000))
        .unwrap();
    let live_ticket = fixture.last_ticket();
    let injected = fixture.claim(CONVERSATION, &live_ticket);
    assert_eq!(envelopes(&injected), [live.envelope]);
    terminated(&fixture.claim(CONVERSATION, &stale));

    // A changed root conversation still refuses the stale batch.
    let switched = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "switched-conv",
        "rootConversationId": "switched-conv",
        "lastUserInput": "after /new"
    });
    assert_eq!(
        subagent_callback(fixture.registry(), fixture.instance(), &switched),
        json!({})
    );
    terminated(&fixture.claim("switched-conv", &stale));
}

fn expire_ticket(fixture: &Fixture, ticket: &str) {
    let path = fixture.files(ticket, "pending");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["expires_ms"] = json!(1);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
}

fn send_stop(
    fixture: &Fixture,
    fully_idle: Option<bool>,
    continuation_active: Option<bool>,
    execution_num: Option<u64>,
) {
    std::thread::sleep(Duration::from_millis(5));
    let mut payload = json!({
        "conversationId": CONVERSATION,
        "cwd": fixture.registry().canonicalize().unwrap(),
        "hookEventName": "Stop"
    });
    if let Some(idle) = fully_idle {
        payload["fullyIdle"] = json!(idle);
    }
    if let Some(active) = continuation_active {
        payload["continuationActive"] = json!(active);
    }
    if let Some(num) = execution_num {
        payload["executionNum"] = json!(num);
    }
    let outcome = feedback::process_hook_event(
        "antigravity",
        fixture.registry(),
        fixture.instance(),
        &serde_json::to_vec(&payload).unwrap(),
        &Native,
    );
    assert!(outcome.recorded);
}

fn run_deliver_to_dev_full(registry: &Path, instance: &str, conversation: &str, prompt: &str) {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let dev_full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let mut process = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["feedback", "hook", "antigravity"])
        .arg(registry)
        .arg("--deliver")
        .env(feedback::INSTANCE_ENV, instance)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(dev_full))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = json!({
        "hookEventName": "PreInvocation",
        "lastUserInput": prompt,
        "conversationId": conversation
    });
    process
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&input).unwrap())
        .unwrap();
    let output = process.wait_with_output().unwrap();
    assert!(
        !output.status.success(),
        "writing injectSteps to /dev/full must fail"
    );
}

struct DevFullHookTransport<'a> {
    instance: &'a str,
    conversation: &'a str,
    ticket: std::cell::RefCell<Option<String>>,
}
impl Transport for DevFullHookTransport<'_> {
    fn call(&self, config: &Config, args: &[String]) -> crewmoor::Result<Value> {
        let result = Native.call(config, args)?;
        if let [agent, prompt, _, ticket] = args
            && agent == "agent"
            && prompt == "prompt"
        {
            run_deliver_to_dev_full(
                &config.feedback_registry,
                self.instance,
                self.conversation,
                ticket,
            );
            self.ticket.replace(Some(ticket.clone()));
        }
        Ok(result)
    }
}

struct AfterPromptTransport<F> {
    clock: Clock,
    after: F,
}
impl<F: Fn(&Config)> Transport for AfterPromptTransport<F> {
    fn call(&self, config: &Config, args: &[String]) -> crewmoor::Result<Value> {
        let result = self.clock.call(config, args)?;
        if let [agent, prompt, _, _] = args
            && agent == "agent"
            && prompt == "prompt"
        {
            (self.after)(config);
        }
        Ok(result)
    }
    fn claim_window(&self) -> Duration {
        self.clock.claim_window()
    }
    fn ticket_ttl(&self) -> Duration {
        self.clock.ticket_ttl()
    }
}

struct QueryFailAfterPrompt {
    clock: Clock,
    prompted: std::cell::Cell<bool>,
}
impl Transport for QueryFailAfterPrompt {
    fn call(&self, config: &Config, args: &[String]) -> crewmoor::Result<Value> {
        if self.prompted.get() && args.first().map(String::as_str) == Some("agent") {
            return Err("synthetic post-submit get error".into());
        }
        let result = self.clock.call(config, args)?;
        if args.get(1).map(String::as_str) == Some("prompt") {
            self.prompted.set(true);
        }
        Ok(result)
    }
    fn claim_window(&self) -> Duration {
        self.clock.claim_window()
    }
    fn ticket_ttl(&self) -> Duration {
        self.clock.ticket_ttl()
    }
}

#[test]
fn first_input_ticket_on_switched_root_records_rejection_and_blocks_sends() {
    let fixture = Fixture::new("working");
    let queued = fixture
        .send("first-ticket-1", &Clock::new(10, 600_000))
        .unwrap();
    assert_eq!(queued.transport, "ticket-queued");
    let ticket = fixture.last_ticket();

    // First PreInvocation on switched root conversation B (no SessionStart) carries the ticket.
    let switched_ticket = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "resumed-conv-b",
        "rootConversationId": "resumed-conv-b",
        "lastUserInput": ticket
    });
    let refused = subagent_callback(fixture.registry(), fixture.instance(), &switched_ticket);
    terminated(&refused);
    assert!(fixture.files(&ticket, "refused").exists());
    assert!(
        feedback::require_unchanged(fixture.registry(), &fixture.binding.dispatcher.context)
            .is_err()
    );
    assert_eq!(
        feedback::registered_session(fixture.registry(), &fixture.binding.dispatcher.context)
            .unwrap()
            .as_deref(),
        Some(CONVERSATION)
    );
    let inv_file = fixture
        .registry()
        .join("instances")
        .join(fixture.instance())
        .join("agy-invocation.json");
    assert!(
        !inv_file.exists(),
        "terminated call must not record turn start"
    );

    // Bidirectional normal sends involving the halted dispatcher are immediately refused.
    assert!(
        fixture
            .send("blocked-to-disp", &Clock::new(10, 600_000))
            .is_err()
    );
    let outgoing = Message {
        id: "blocked-from-disp".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "must not send after root switch".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(message::send(&fixture.binding, &outgoing, &Clock::new(10, 600_000)).is_err());
}

#[test]
fn root_switch_ticket_halts_even_when_journal_lock_is_held() {
    let fixture = Fixture::new("working");
    let queued = fixture
        .send("locked-ticket-1", &Clock::new(10, 600_000))
        .unwrap();
    assert_eq!(queued.transport, "ticket-queued");
    let ticket = fixture.last_ticket();

    let instance_root = fixture
        .registry()
        .join("instances")
        .join(fixture.instance());
    let held = crewmoor::record::Lock::take(&instance_root).unwrap();
    let switched_ticket = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "resumed-conv-locked",
        "rootConversationId": "resumed-conv-locked",
        "lastUserInput": ticket
    });
    let refused = subagent_callback(fixture.registry(), fixture.instance(), &switched_ticket);
    drop(held);

    terminated(&refused);
    assert!(fixture.files(&ticket, "refused").exists());
    assert!(
        feedback::require_unchanged(fixture.registry(), &fixture.binding.dispatcher.context)
            .is_err()
    );
    assert_eq!(
        feedback::registered_session(fixture.registry(), &fixture.binding.dispatcher.context)
            .unwrap()
            .as_deref(),
        Some(CONVERSATION)
    );
    assert!(
        fixture
            .send("blocked-to-disp-locked", &Clock::new(10, 600_000))
            .is_err()
    );
    let outgoing = Message {
        id: "blocked-from-disp-locked".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "must not send after locked root switch".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(message::send(&fixture.binding, &outgoing, &Clock::new(10, 600_000)).is_err());
}

#[test]
fn hook_stdout_write_failure_reports_unconfirmed_without_confirming_injection() {
    let fixture = Fixture::new("idle");
    let transport = DevFullHookTransport {
        instance: fixture.instance(),
        conversation: CONVERSATION,
        ticket: std::cell::RefCell::new(None),
    };
    let error = fixture
        .send("dev-full-1", &transport)
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with(message::SUBMISSION_UNCONFIRMED),
        "write failure must be unconfirmed, got: {error}"
    );
    assert!(error.contains("do not automatically resend"), "{error}");
    let ticket = transport.ticket.take().unwrap();
    assert!(!fixture.files(&ticket, "pending").exists());
    assert!(!fixture.files(&ticket, "injected").exists());
    assert!(fixture.files(&ticket, "failed").exists());
    let inv_file = fixture
        .registry()
        .join("instances")
        .join(fixture.instance())
        .join("agy-invocation.json");
    assert!(
        !inv_file.exists(),
        "failed write must not record turn start"
    );
    // At-most-once: retrying the same ticket later terminates without leaking the body.
    terminated(&fixture.claim(CONVERSATION, &ticket));
}

#[test]
fn halted_session_stops_repeating_terminate_for_same_refused_batch() {
    let fixture = Fixture::new("working");
    let queued = fixture
        .send("halted-batch-1", &Clock::new(10, 600_000))
        .unwrap();
    assert_eq!(queued.transport, "ticket-queued");
    let ticket = fixture.last_ticket();

    // Ordinary input on switched root conv B halts the session.
    let switched_ordinary = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "halted-conv-b",
        "rootConversationId": "halted-conv-b",
        "lastUserInput": "ordinary prompt on B"
    });
    assert_eq!(
        subagent_callback(fixture.registry(), fixture.instance(), &switched_ordinary),
        json!({})
    );

    // First arrival of the old ticket in B refuses and terminates.
    let first_refusal = fixture.claim("halted-conv-b", &ticket);
    terminated(&first_refusal);
    assert!(fixture.files(&ticket, "refused").exists());

    // Refused tickets NEVER pass via same_terminated_batch or on a halted session (#140).
    let followup = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "halted-conv-b",
        "rootConversationId": "halted-conv-b",
        "lastUserInput": ticket,
        "invocationNum": 1
    });
    terminated(&subagent_callback(
        fixture.registry(),
        fixture.instance(),
        &followup,
    ));
    terminated(&fixture.claim("halted-conv-b", &ticket));
    assert!(
        feedback::require_unchanged(fixture.registry(), &fixture.binding.dispatcher.context)
            .is_err()
    );
    assert!(
        fixture
            .send("still-halted", &Clock::new(10, 600_000))
            .is_err()
    );
}

#[test]
fn idle_continuation_stop_and_missing_fully_idle_end_working_state() {
    let fixture = Fixture::screen("idle");
    let clock = Clock::new(20, 600_000);

    // Start turn -> working.
    assert_eq!(fixture.claim(CONVERSATION, "turn 1"), json!({}));
    assert_eq!(
        fixture.send("cont-1", &clock).unwrap().transport,
        "ticket-queued"
    );

    // executionNum=1, fullyIdle=true, continuationActive=true MUST end working state.
    send_stop(&fixture, Some(true), Some(true), Some(1));
    let err = fixture.send("cont-2", &clock).unwrap_err().to_string();
    assert!(err.contains("task not released"), "{err}");
    assert!(!fixture.files(&fixture.last_ticket(), "pending").exists());

    // New turn + fullyIdle=false keeps working state.
    assert_eq!(fixture.claim(CONVERSATION, "turn 2"), json!({}));
    send_stop(&fixture, Some(false), Some(false), Some(0));
    assert_eq!(
        fixture.send("cont-3", &clock).unwrap().transport,
        "ticket-queued"
    );

    // Missing fullyIdle (even with continuationActive=true) lacks working evidence -> unknown -> revokes.
    send_stop(&fixture, None, Some(true), Some(1));
    let err = fixture.send("cont-4", &clock).unwrap_err().to_string();
    assert!(err.contains("task not released"), "{err}");
    assert!(!fixture.files(&fixture.last_ticket(), "pending").exists());

    // Missing both fields also revokes.
    assert_eq!(fixture.claim(CONVERSATION, "turn 3"), json!({}));
    send_stop(&fixture, None, None, None);
    let err = fixture.send("cont-5", &clock).unwrap_err().to_string();
    assert!(err.contains("task not released"), "{err}");
}

#[test]
fn revoke_instance_isolates_unreadable_pending_and_preserves_other_instances() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new("working");
    let clock = Clock::new(10, 600_000);
    fixture.send("rev-ok-1", &clock).unwrap();
    let readable = fixture.last_ticket();
    fixture.send("rev-bad-1", &clock).unwrap();
    let unreadable = fixture.last_ticket();

    // Plant another instance's pending ticket and a corrupt file to verify isolation.
    let other_path = fixture
        .tickets()
        .join(format!("{}.pending", "b".repeat(32)));
    let other_pending = json!({
        "recipient_instance": "other-instance",
        "expected_conversation_id": "other-conv",
        "message_id": "other-1",
        "envelope": "{}",
        "created_ms": 1,
        "expires_ms": u64::MAX
    });
    fs::write(&other_path, serde_json::to_vec(&other_pending).unwrap()).unwrap();
    let corrupt_path = fixture.tickets().join("corrupt-other-team.pending");
    fs::write(&corrupt_path, b"not-json").unwrap();

    // Make one ticket unreadable; revoke_instance skips it without breaking valid revocation.
    let unreadable_path = fixture.files(&unreadable, "pending");
    fs::set_permissions(&unreadable_path, fs::Permissions::from_mode(0o000)).unwrap();
    let revoked = antigravity::revoke_instance(fixture.registry(), fixture.instance()).unwrap();
    fs::set_permissions(&unreadable_path, fs::Permissions::from_mode(0o600)).unwrap();

    assert_eq!(revoked, 1);
    assert!(!fixture.files(&readable, "pending").exists());
    assert!(other_path.exists());
    assert!(corrupt_path.exists());
}

#[test]
fn revoked_or_expired_ticket_during_wait_does_not_return_ticket_queued() {
    let fixture = Fixture::new("working");
    let registry = fixture.registry().to_path_buf();
    let instance = fixture.instance().to_string();

    // Case 1: Ticket revoked while sender waits on a working receiver.
    let revoker = AfterPromptTransport {
        clock: Clock::new(20, 600_000),
        after: move |_: &Config| {
            assert_eq!(
                antigravity::revoke_instance(&registry, &instance).unwrap(),
                1
            );
        },
    };
    let err = fixture
        .send("wait-revoked-1", &revoker)
        .unwrap_err()
        .to_string();
    assert!(err.contains("revoked before queuing"), "{err}");
    assert!(err.contains("task not released"), "{err}");

    // Case 2: Ticket expires before the wait ends.
    let err = fixture
        .send("wait-expired-1", &Clock::new(25, 1))
        .unwrap_err()
        .to_string();
    assert!(err.contains("expired before queuing"), "{err}");
    assert!(err.contains("task not released"), "{err}");
    assert!(!fixture.files(&fixture.last_ticket(), "pending").exists());

    // Case 3: Concurrent claim during wait on working receiver still yields hook-injected.
    let hook = agy_hook::HookTransport::new(fixture.instance(), CONVERSATION);
    let receipt = fixture.send("wait-claimed-1", &hook).unwrap();
    assert_eq!(receipt.transport, "hook-injected");
}

#[test]
fn receiver_identity_change_after_submit_revokes_ticket_instead_of_queuing() {
    let fixture = Fixture::new("working");
    let state = fixture.binding.config.socket.with_extension("json");
    let switcher = AfterPromptTransport {
        clock: Clock::new(20, 600_000),
        after: move |_: &Config| {
            let mut doc: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
            doc["w1:p1"]["terminal_id"] = json!("replaced-terminal-id");
            fs::write(&state, serde_json::to_vec(&doc).unwrap()).unwrap();
        },
    };
    let err = fixture
        .send("id-shift-1", &switcher)
        .unwrap_err()
        .to_string();
    assert!(err.contains("location changed"), "{err}");
    assert!(err.contains("ticket revoked; task not released"), "{err}");
    assert!(err.contains("do not automatically resend"), "{err}");
    assert!(!fixture.files(&fixture.last_ticket(), "pending").exists());
}

#[test]
fn receiver_query_error_after_submit_revokes_ticket_instead_of_queuing() {
    let fixture = Fixture::new("working");
    let transport = QueryFailAfterPrompt {
        clock: Clock::new(20, 600_000),
        prompted: std::cell::Cell::new(false),
    };
    let err = fixture
        .send("query-err-1", &transport)
        .unwrap_err()
        .to_string();
    assert!(err.contains("synthetic post-submit get error"), "{err}");
    assert!(err.contains("ticket revoked; task not released"), "{err}");
    assert!(err.contains("do not automatically resend"), "{err}");
    assert!(!fixture.files(&fixture.last_ticket(), "pending").exists());
}

#[test]
fn concurrent_injection_wins_even_if_receiver_identity_changes_after_submit() {
    let fixture = Fixture::new("working");
    let registry = fixture.registry().to_path_buf();
    let instance = fixture.instance().to_string();
    let state = fixture.binding.config.socket.with_extension("json");
    let racer = AfterPromptTransport {
        clock: Clock::new(20, 600_000),
        after: move |config: &Config| {
            let sent: Value = serde_json::from_slice(
                &fs::read(config.socket.with_extension("submitted")).unwrap(),
            )
            .unwrap();
            let ticket = sent["args"][4].as_str().unwrap();
            let reply = agy_hook::callback(&registry, &instance, CONVERSATION, ticket);
            assert!(reply["injectSteps"].is_array());
            let mut doc: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
            doc["w1:p1"]["terminal_id"] = json!("replaced-after-inject");
            fs::write(&state, serde_json::to_vec(&doc).unwrap()).unwrap();
        },
    };
    let receipt = fixture.send("race-inject-1", &racer).unwrap();
    assert_eq!(receipt.transport, "hook-injected");
}

#[test]
fn tui_antigravity_reply_injects_roles_full_reply_to_and_verbatim_body_once() {
    let fixture = Fixture::new("idle");
    let transport = agy_hook::HookTransport::new(fixture.instance(), CONVERSATION);
    let reply = Message {
        id: "reply-tui-42".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some("req-tui-42".into()),
        content: "中文回复\n```rust\nlet p = \"a\\\\b\";\n```\n含\x1b[201~原文".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let receipt = message::send(&fixture.binding, &reply, &transport).unwrap();
    assert_eq!(receipt.transport, "hook-injected");
    let ticket = transport.ticket.take().unwrap();
    assert!(ticket.starts_with("CM-"));
    assert!(!ticket.contains("中文回复"));

    let output = transport.reply.take().unwrap();
    let injected = envelopes(&output);
    assert_eq!(injected.len(), 1);
    let delivered = &injected[0];
    assert_eq!(delivered, &receipt.envelope.render().unwrap());
    assert!(delivered.starts_with("【CrewMoor】worker → dispatcher\n"));
    assert!(delivered.contains("团队 agy-ticket-test · 消息 reply-tui-42 · 回复 req-tui-42"));
    assert!(delivered.contains(&reply.content));
    assert_eq!(fixture.last_ticket(), ticket);
    let prompts =
        fs::read_to_string(fixture.binding.config.socket.with_extension("prompts")).unwrap();
    assert_eq!(prompts.lines().count(), 1);
}

struct MutatedPromptReply {
    clock: Clock,
    kind: &'static str,
    shift_terminal: bool,
}
impl Transport for MutatedPromptReply {
    fn call(&self, config: &Config, args: &[String]) -> crewmoor::Result<Value> {
        let mut reply = self.clock.call(config, args)?;
        if args.get(1).map(String::as_str) == Some("prompt") {
            reply["type"] = json!(self.kind);
            if self.shift_terminal {
                reply["agent"]["terminal_id"] = json!("shifted-after-prompt");
            }
        }
        Ok(reply)
    }
    fn claim_window(&self) -> Duration {
        self.clock.claim_window()
    }
    fn ticket_ttl(&self) -> Duration {
        self.clock.ticket_ttl()
    }
}

struct PromptTimeoutTransport {
    clock: Clock,
    ticket: std::cell::RefCell<Option<String>>,
}
impl Transport for PromptTimeoutTransport {
    fn call(&self, config: &Config, args: &[String]) -> crewmoor::Result<Value> {
        if let [agent, prompt, _, ticket] = args
            && agent == "agent"
            && prompt == "prompt"
        {
            self.ticket.replace(Some(ticket.clone()));
            return Err(crewmoor::failure::NativeFailure {
                code: "timeout".into(),
                message: "owned CLI 1 timed out; request outcome unknown; never resend".into(),
            }
            .into());
        }
        self.clock.call(config, args)
    }
    fn claim_window(&self) -> Duration {
        self.clock.claim_window()
    }
    fn ticket_ttl(&self) -> Duration {
        self.clock.ticket_ttl()
    }
}

struct BreakBinaryOnPrompt {
    clock: Clock,
}
impl Transport for BreakBinaryOnPrompt {
    fn call(&self, config: &Config, args: &[String]) -> crewmoor::Result<Value> {
        if args.get(1).map(String::as_str) == Some("prompt") {
            let mut broken: Config =
                serde_json::from_value(serde_json::to_value(config).unwrap()).unwrap();
            broken.runtime_binary = config.socket.with_extension("missing-bin");
            return self.clock.call(&broken, args);
        }
        self.clock.call(config, args)
    }
    fn claim_window(&self) -> Duration {
        self.clock.claim_window()
    }
    fn ticket_ttl(&self) -> Duration {
        self.clock.ticket_ttl()
    }
}

struct BadJsonOnPrompt {
    clock: Clock,
    ticket: std::cell::RefCell<Option<String>>,
}
impl Transport for BadJsonOnPrompt {
    fn call(&self, config: &Config, args: &[String]) -> crewmoor::Result<Value> {
        if args.get(1).map(String::as_str) == Some("prompt") {
            self.ticket.replace(Some(args[3].clone()));
            set_socket_mode(&config.socket, "bad-json");
        }
        self.clock.call(config, args)
    }
    fn claim_window(&self) -> Duration {
        self.clock.claim_window()
    }
    fn ticket_ttl(&self) -> Duration {
        self.clock.ticket_ttl()
    }
}

fn set_socket_mode(socket: &Path, mode: &str) {
    let path = socket.with_extension("json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc["mode"] = json!(mode);
    fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
}

fn assert_unconfirmed_late_claim(fixture: &Fixture, id: &str, err: &str, ticket: &str) {
    assert!(err.starts_with(message::SUBMISSION_UNCONFIRMED), "{err}");
    assert!(!err.contains("ticket revoked"), "{err}");
    assert!(!err.contains("task not released"), "{err}");
    assert!(fixture.files(ticket, "pending").exists());
    let output = fixture.claim(CONVERSATION, ticket);
    assert!(output.get("terminationBehavior").is_none(), "{output}");
    assert!(envelopes(&output)[0].contains(&format!("synthetic business body {id}")));
}

#[test]
fn tui_post_spawn_ambiguous_outcomes_keep_pending_ticket_and_pre_spawn_revokes() {
    let fixture = Fixture::new("idle");

    // 1. After agent_prompted, binding.verify failure keeps `.pending` and reports unconfirmed.
    let verify_fail = MutatedPromptReply {
        clock: Clock::new(30, 600_000),
        kind: "agent_prompted",
        shift_terminal: true,
    };
    let err = fixture
        .send("tui-verify-1", &verify_fail)
        .unwrap_err()
        .to_string();
    assert_unconfirmed_late_claim(&fixture, "tui-verify-1", &err, &fixture.last_ticket());

    // 2. CLI timeout during agent prompt may have delivered the ticket: keep `.pending`.
    let timed_out = PromptTimeoutTransport {
        clock: Clock::new(30, 600_000),
        ticket: std::cell::RefCell::new(None),
    };
    let err = fixture
        .send("tui-timeout-1", &timed_out)
        .unwrap_err()
        .to_string();
    let ticket = timed_out.ticket.take().unwrap();
    assert_unconfirmed_late_claim(&fixture, "tui-timeout-1", &err, &ticket);

    // 3. Unstructured post-spawn CLI failure (`unknown`) keeps `.pending` for late claim.
    fixture.set("prompt_failure", json!(true));
    let err = fixture
        .send("tui-unknown-1", &Clock::new(30, 600_000))
        .unwrap_err()
        .to_string();
    fixture.set("prompt_failure", json!(false));
    assert_unconfirmed_late_claim(&fixture, "tui-unknown-1", &err, &fixture.last_ticket());

    // 4. Unexpected non-agent_prompted reply after child started keeps `.pending`.
    let unacked = MutatedPromptReply {
        clock: Clock::new(30, 600_000),
        kind: "unexpected_reply",
        shift_terminal: false,
    };
    let err = fixture
        .send("tui-unacked-1", &unacked)
        .unwrap_err()
        .to_string();
    assert_unconfirmed_late_claim(&fixture, "tui-unacked-1", &err, &fixture.last_ticket());

    // 5. Post-spawn stdout decode failure (`bad-json`) keeps `.pending` for late claim.
    let bad_json = BadJsonOnPrompt {
        clock: Clock::new(30, 600_000),
        ticket: std::cell::RefCell::new(None),
    };
    let err = fixture
        .send("tui-bad-json-1", &bad_json)
        .unwrap_err()
        .to_string();
    fixture.set("mode", json!(""));
    let ticket = bad_json.ticket.take().unwrap();
    assert_unconfirmed_late_claim(&fixture, "tui-bad-json-1", &err, &ticket);

    // 6. Pre-spawn CLI failure (`SpawnError`) proves nothing was sent: revoke immediately.
    let pre_spawn = BreakBinaryOnPrompt {
        clock: Clock::new(30, 600_000),
    };
    let err = fixture
        .send("tui-prespawn-1", &pre_spawn)
        .unwrap_err()
        .to_string();
    assert!(!err.starts_with(message::SUBMISSION_UNCONFIRMED), "{err}");
    assert!(err.contains("task not released"), "{err}");
    let pending: Vec<_> = fs::read_dir(fixture.tickets())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .and_then(|ext| ext.to_str())
                == Some("pending")
        })
        .collect();
    assert!(pending.is_empty());
}

fn backdate_pending_ticket(path: &Path, age_ms: u64) {
    let mut record: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let created = record["created_ms"].as_u64().unwrap();
    record["created_ms"] = json!(created.saturating_sub(age_ms));
    fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
}

#[test]
fn tui_reconcile_verifies_wait_idle_and_pre_invocation_before_atomic_revocation() {
    let fixture = Fixture::new("working");
    let binding_path = fixture.registry().join("binding.json");
    fs::write(&binding_path, serde_json::to_vec(&fixture.binding).unwrap()).unwrap();

    // Queue one pending ticket while working.
    let queued = fixture.send("tui-rec-1", &Clock::new(20, 600_000)).unwrap();
    assert_eq!(queued.transport, "ticket-queued");
    let ticket = fixture.last_ticket();
    let pending_path = fixture.files(&ticket, "pending");
    assert!(pending_path.exists());

    // 1. Fresh ticket (< 15s) is refused.
    let fresh_err = message::reconcile(&binding_path, &fixture.binding, "tui-rec-1", &Native)
        .unwrap_err()
        .to_string();
    assert!(fresh_err.contains("draft_wait"), "{fresh_err}");
    assert!(pending_path.exists());

    // Age the ticket past the 15s TUI wait window.
    backdate_pending_ticket(&pending_path, 20_000);

    // 2. Native working status refuses reconciliation.
    let working_err = message::reconcile(&binding_path, &fixture.binding, "tui-rec-1", &Native)
        .unwrap_err()
        .to_string();
    assert!(working_err.contains("working"), "{working_err}");
    assert!(pending_path.exists());

    // 3. Switch to native idle, but active PreInvocation still refuses reconciliation.
    fixture.set(
        "w1:p1",
        json!({"agent":"agy","pane_id":"w1:p1","terminal_id":"one","workspace_id":"w1",
            "agent_status":"idle","screen_detection_skipped":true}),
    );
    assert_eq!(fixture.claim(CONVERSATION, "turn in flight"), json!({}));
    let active_err = message::reconcile(&binding_path, &fixture.binding, "tui-rec-1", &Native)
        .unwrap_err()
        .to_string();
    assert!(active_err.contains("PreInvocation"), "{active_err}");
    assert!(pending_path.exists());

    // 4. Non-idle Stop still refuses reconciliation.
    send_stop(&fixture, Some(false), Some(true), Some(1));
    let non_idle_err = message::reconcile(&binding_path, &fixture.binding, "tui-rec-1", &Native)
        .unwrap_err()
        .to_string();
    assert!(non_idle_err.contains("fullyIdle=true"), "{non_idle_err}");
    assert!(pending_path.exists());

    // 5. Idle Stop clears in-flight PreInvocation -> reconcile atomically revokes and records receipt.
    send_stop(&fixture, Some(true), Some(false), Some(1));
    let report = message::reconcile(&binding_path, &fixture.binding, "tui-rec-1", &Native).unwrap();
    assert_eq!(report.from, "worker");
    assert_eq!(report.to, "dispatcher");
    assert_eq!(report.terminal_state, "idle");
    assert!(report.receipt_recorded);
    assert!(!pending_path.exists());
    // At-most-once: late Hook arrival terminates without releasing the body.
    terminated(&fixture.claim(CONVERSATION, &ticket));

    let queried = message::query(&binding_path, &fixture.binding, "tui-rec-1").unwrap();
    assert_eq!(queried.delivery.status, "ticket_revoked");
    assert_eq!(
        queried.delivery.failure_kind.as_deref(),
        Some("orphan_ticket_revoked")
    );
    let compact = message::format_query_compact(&queried);
    assert!(compact.contains("安全对账撤销"), "{compact}");
}

#[test]
fn tui_screen_detected_reconcile_requires_native_idle_stop_hook() {
    let fixture = Fixture::screen("idle");
    let binding_path = fixture.registry().join("binding.json");
    fs::write(&binding_path, serde_json::to_vec(&fixture.binding).unwrap()).unwrap();

    assert_eq!(fixture.claim(CONVERSATION, "turn 1"), json!({}));
    fixture
        .send("tui-hook-rec", &Clock::new(20, 600_000))
        .unwrap();
    let ticket = fixture.last_ticket();
    let pending_path = fixture.files(&ticket, "pending");
    backdate_pending_ticket(&pending_path, 20_000);

    // Without native Stop, screen-detected idle is unknown -> refused.
    let unknown_err = message::reconcile(&binding_path, &fixture.binding, "tui-hook-rec", &Native)
        .unwrap_err()
        .to_string();
    assert!(unknown_err.contains("unknown"), "{unknown_err}");
    assert!(pending_path.exists());

    // Native idle Stop proves idle -> reconcile succeeds with hook-idle state.
    send_stop(&fixture, Some(true), Some(false), Some(1));
    let report =
        message::reconcile(&binding_path, &fixture.binding, "tui-hook-rec", &Native).unwrap();
    assert_eq!(report.terminal_state, "hook-idle");
    assert!(!pending_path.exists());
}

#[test]
fn shared_dispatcher_reconcile_rejects_wrong_binding_and_legacy_tickets() {
    let fixture = Fixture::new("working");
    let binding_a_path = fixture.registry().join("binding-a.json");
    fs::write(
        &binding_a_path,
        serde_json::to_vec(&fixture.binding).unwrap(),
    )
    .unwrap();

    // Register a second worker B sharing the exact same Antigravity dispatcher D and registry.
    let worker_b = register(
        fixture.registry(),
        "worker-b",
        AgentKind::Codex,
        "worker-b-session",
    );
    let spawned_b = agents::Agents::spawn(fixture.registry(), &[("w1:p3", "codex")]);
    let state_path = fixture.binding.config.socket.with_extension("json");
    let mut state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["w1:p3"] = json!({
        "agent": "codex",
        "pane_id": "w1:p3",
        "terminal_id": "three",
        "workspace_id": "w1",
        "agent_session": {"kind": "id", "value": "worker-b-session"},
        "agent_status": "working"
    });
    for (k, v) in spawned_b.processes().as_object().unwrap() {
        state["processes"][k] = v.clone();
    }
    fs::write(&state_path, state.to_string()).unwrap();

    let mut config_b: Config =
        serde_json::from_value(serde_json::to_value(&fixture.binding.config).unwrap()).unwrap();
    config_b.worker = Peer {
        instance: worker_b,
        handle: "w1:p3".into(),
        agent_executable: Some(agents::EXECUTABLE.into()),
        launch: None,
    };
    let binding_b = Binding::bind(config_b, &Native).unwrap();
    let binding_b_path = fixture.registry().join("binding-b.json");
    fs::write(&binding_b_path, serde_json::to_vec(&binding_b).unwrap()).unwrap();

    // Worker A sends a ticket to shared dispatcher D, then D becomes idle.
    let queued = fixture.send("shared-x", &Clock::new(20, 600_000)).unwrap();
    assert_eq!(queued.transport, "ticket-queued");
    let ticket = fixture.last_ticket();
    let pending_path = fixture.files(&ticket, "pending");
    backdate_pending_ticket(&pending_path, 20_000);
    fixture.set(
        "w1:p1",
        json!({"agent":"agy","pane_id":"w1:p1","terminal_id":"one","workspace_id":"w1",
            "agent_status":"idle","screen_detection_skipped":true}),
    );

    // Wrong binding B-D MUST NOT match/revoke A-D's ticket or forge a receipt.
    let wrong_err = message::reconcile(&binding_b_path, &binding_b, "shared-x", &Native)
        .unwrap_err()
        .to_string();
    assert!(
        wrong_err.contains("no pending Antigravity ticket"),
        "{wrong_err}"
    );
    assert!(pending_path.exists());
    assert!(!message::receipt_log_path(&binding_b_path).unwrap().exists());
    assert!(!message::receipt_log_path(&binding_a_path).unwrap().exists());

    // Correct binding A-D reconciles and records the receipt ONLY on A-D.
    let ok = message::reconcile(&binding_a_path, &fixture.binding, "shared-x", &Native).unwrap();
    assert_eq!(ok.from, "worker");
    assert_eq!(ok.to, "dispatcher");
    assert!(ok.receipt_recorded);
    assert!(!pending_path.exists());
    assert!(!message::receipt_log_path(&binding_b_path).unwrap().exists());
    let q_a = message::query(&binding_a_path, &fixture.binding, "shared-x").unwrap();
    assert_eq!(q_a.delivery.status, "ticket_revoked");

    // Legacy ticket lacking `sender_instance` provenance MUST be refused.
    let legacy_path = fixture
        .tickets()
        .join(format!("{}.pending", "e".repeat(32)));
    let legacy = json!({
        "recipient_instance": fixture.instance(),
        "expected_conversation_id": CONVERSATION,
        "message_id": "legacy-x",
        "envelope": "{}",
        "created_ms": 1,
        "expires_ms": u64::MAX
    });
    fs::write(&legacy_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let legacy_err = message::reconcile(&binding_a_path, &fixture.binding, "legacy-x", &Native)
        .unwrap_err()
        .to_string();
    assert!(
        legacy_err.contains("lacks sender instance provenance"),
        "{legacy_err}"
    );
    assert!(legacy_path.exists());
}
