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
    envelope: Value,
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
            core_id: None,
            core_version: None,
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
            envelope: json!(receipt.envelope),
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
            agent_version: "synthetic".into(),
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
        reply_to: None,
        content: format!("synthetic business body {id}"),
    }
}

fn terminated(output: &Value) {
    assert_eq!(output["terminationBehavior"], "terminate");
    assert!(output["injectSteps"][0]["userMessage"].is_null());
    assert!(!output.to_string().contains("synthetic business body"));
}

fn envelopes(output: &Value) -> Vec<Value> {
    output["injectSteps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| serde_json::from_str(step["userMessage"].as_str().unwrap()).unwrap())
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
    let claimed = fixture.files(&ticket, "claimed");
    assert_eq!(
        fs::metadata(&claimed).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let record: Value = serde_json::from_slice(&fs::read(claimed).unwrap()).unwrap();
    assert_eq!(record["recipient_instance"], fixture.instance());
    assert_eq!(record["expected_conversation_id"], CONVERSATION);
    assert_eq!(record["message_id"], "isolated-1");
    assert!(record["expires_ms"].as_u64() > record["created_ms"].as_u64());
    assert!(!fixture.files(&ticket, "pending").exists());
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
    assert!(fixture.files(&a, "claimed").exists());
    assert!(fixture.files(&b, "claimed").exists());
    terminated(&fixture.claim(CONVERSATION, &format!("{b}\r\n  {a}  \n")));
}

#[test]
fn expired_or_unknown_tickets_terminate_and_never_leak_to_the_model() {
    let fixture = Fixture::new("working");
    let expired = fixture.send("expired-1", &Clock::new(10, 1));
    assert_eq!(expired.unwrap().transport, "ticket-queued");
    let stale = fixture.last_ticket();
    std::thread::sleep(Duration::from_millis(20));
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
    assert!(fixture.files(&ticket, "claimed").exists());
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
    let envelope = &envelopes(&output)[0];
    assert_eq!(
        envelope["feedback_view"]["fact"]["record"]["event"],
        "SessionEnd"
    );
    assert!(envelope.get("recipient_constraints").is_none());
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
    terminated(&fixture.claim(CONVERSATION, &ticket));
    assert!(!fixture.files(&ticket, "claimed").exists());
}

#[test]
fn failed_submission_withdraws_the_ticket_before_returning() {
    let fixture = Fixture::new("working");
    fixture.set("prompt_failure", json!(true));
    let error = fixture
        .send("failed-1", &Clock::new(30, 600_000))
        .unwrap_err()
        .to_string();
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
    let expired = fixture.send("loop-expired-1", &Clock::new(10, 1)).unwrap();
    assert_eq!(expired.transport, "ticket-queued");
    let stale = fixture.last_ticket();
    std::thread::sleep(Duration::from_millis(20));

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
