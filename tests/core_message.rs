mod core_message_support;
#[path = "support/rule_selection.rs"]
mod rule_selection;
use core_message_support::Fixture;
use crewmoor::{
    message::{self, Binding, Message, Native, Transport},
    native::strings,
};
use serde_json::json;
use std::{fs, process::Command};

fn request() -> Message {
    Message {
        id: "core-request-1".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        reply_to: None,
        content: "literal JSON quote \" newline\n中文 $(no shell)".into(),
    }
}

#[test]
fn antigravity_core_dispatch_uses_the_native_idle_gate_and_hook_receipt() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    let transport = agy_hook::HookTransport::new(&binding.worker.context.instance, "native-worker");
    set_antigravity_status(&fixture, "idle");
    let message = request();
    let receipt = message::send(&binding, &message, &transport).unwrap();
    assert_eq!(receipt.transport, "hook-injected");
    assert!(receipt.native_turn.is_none());
    let output = transport.reply.take().unwrap();
    let text = output["injectSteps"][0]["userMessage"].as_str().unwrap();
    assert_eq!(text, receipt.envelope.render().unwrap());
    assert!(text.starts_with("【CrewMoor】dispatcher → worker\n"));
    let ticket = transport.ticket.take().unwrap();
    assert!(!ticket.contains(&message.content));
    assert_eq!(
        fixture.sends(),
        [serde_json::json!({"terminal":"t1","text":ticket,"force":false,"wait":false,"if":"idle"})]
    );
}

#[test]
fn antigravity_core_never_types_while_the_native_status_is_unknown_or_blocked() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    assert!(message::send(&binding, &request(), &Native).is_err());
    set_antigravity_status(&fixture, "blocked");
    assert!(message::send(&binding, &request(), &Native).is_err());
    assert!(fixture.sends().is_empty());
}

#[test]
fn antigravity_core_preserves_native_permission_refusal_even_after_done() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    set_antigravity_status(&fixture, "done");
    fixture.state.lock().unwrap()["mode"] = serde_json::json!("blocked");
    let denied = message::send(&binding, &request(), &Native)
        .unwrap_err()
        .to_string();
    assert!(denied.contains("native dialog needs attention"));
    let sent = fixture.sends();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["force"], false);
    assert!(sent[0].get("if").is_none());
}

fn set_antigravity_status(fixture: &Fixture, status: &str) {
    let mut state = fixture.state.lock().unwrap();
    state["t1"]["reported"] = serde_json::json!(true);
    state["t1"]["status"] = serde_json::json!({"app":"agy","state":status});
}
#[test]
fn native_socket_protocol_delivers_both_directions_without_cli_autostart_or_state_fields() {
    let fixture = Fixture::new();
    let binding = fixture.bind();
    assert_eq!(binding.config.runtime, crewmoor::config::Runtime::Core);
    assert!(binding.worker.terminal_id.is_none());
    let original = request();
    let receipt = message::send(&binding, &original, &Native).unwrap();
    assert_eq!(receipt.transport, "accepted");
    assert_eq!(receipt.native_turn, Some(0));
    let reply = Message {
        id: "core-reply-1".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        reply_to: Some("core-request-1".into()),
        content: "Agent-authored synthetic reply".into(),
    };
    message::send(&binding, &reply, &Native).unwrap();
    let sends = fixture.sends();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0]["terminal"], "t1");
    assert_eq!(sends[1]["terminal"], "t0");
    assert_eq!(sends[0]["force"], false);
    assert_eq!(sends[0]["wait"], false);
    assert!(sends[0].get("if").is_none());
    assert!(sends[0].get("caller").is_none());
    let wire = sends[0]["text"].as_str().unwrap();
    assert_eq!(wire, receipt.envelope.render().unwrap());
    assert!(wire.starts_with(
        "【CrewMoor】dispatcher → worker\n团队 core-message-test · 消息 core-request-1\n\n"
    ));
    assert!(wire.contains(&request().content));
    let reply_wire = sends[1]["text"].as_str().unwrap();
    assert!(
        reply_wire.contains("团队 core-message-test · 消息 core-reply-1 · 回复 core-request-1")
    );
    let view =
        crewmoor::feedback::show(fixture.dir.path(), &binding.worker.context.instance).unwrap();
    assert_eq!(view["agent_state"], "unknown");
    assert!(view["latest_native_event"].is_null());
}

#[test]
fn core_cli_and_public_entry_each_submit_one_envelope_with_current_receiver_constraints() {
    let fixture = Fixture::new();
    crewmoor::team::update_constraint(fixture.dir.path(), "worker", "  core 约束\n\\path  ")
        .unwrap();
    crewmoor::team::update_constraint(fixture.dir.path(), "dispatcher", "dispatch only").unwrap();
    let binding = fixture.bind();
    let original = request();
    let receipt = message::send(&binding, &original, &Native).unwrap();
    let value = serde_json::to_value(receipt).unwrap();
    assert_eq!(value["native_turn"], 0);
    assert_eq!(
        value["envelope"]["recipient_constraints"],
        "  core 约束\n\\path  "
    );
    assert!(value.get("constraint").is_none());
    let binding_path = fixture.dir.path().join("binding.json");
    let message_path = fixture.dir.path().join("message.json");
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    fs::write(&message_path, serde_json::to_vec(&original).unwrap()).unwrap();
    crewmoor::team::update_constraint(fixture.dir.path(), "worker", "new value").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args([
            "message",
            "send",
            binding_path.to_str().unwrap(),
            message_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["envelope"]["recipient_constraints"], "new value");
    assert!(value.get("constraint").is_none());
    let reply = Message {
        from: "worker".into(),
        to: "dispatcher".into(),
        ..request()
    };
    let receipt = message::send(&binding, &reply, &Native).unwrap();
    assert_eq!(receipt.envelope.recipient_constraints, "dispatch only");
    let sends = fixture.sends();
    assert_eq!(sends.len(), 3);
    assert_eq!(sends[0]["terminal"], "t1");
    assert_eq!(sends[1]["terminal"], "t1");
    assert_eq!(sends[2]["terminal"], "t0");
    let first = sends[0]["text"].as_str().unwrap();
    assert!(first.contains(&original.content));
    assert!(first.find(&original.content).unwrap() < first.find("── 角色约束 ──").unwrap());
    assert!(first.ends_with("  core 约束\n\\path  "));
}

#[test]
fn cli_unknown_submission_has_no_accepted_or_constraint_receipt_and_never_retries() {
    let fixture = Fixture::new();
    crewmoor::team::update_constraint(fixture.dir.path(), "worker", "constraint").unwrap();
    let binding = fixture.bind();
    fixture.state.lock().unwrap()["mode"] = json!("lost");
    let binding_path = fixture.dir.path().join("binding.json");
    let message_path = fixture.dir.path().join("message.json");
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    fs::write(&message_path, serde_json::to_vec(&request()).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args([
            "message",
            "send",
            binding_path.to_str().unwrap(),
            message_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("submission unconfirmed"));
    assert_eq!(fixture.sends().len(), 1);
}
#[test]
fn core_forwards_readable_hook_and_authored_report_with_unchanged_send_parameters() {
    let fixture = Fixture::new();
    crewmoor::team::update_constraint(
        fixture.dir.path(),
        "dispatcher",
        "dispatcher feedback constraint",
    )
    .unwrap();
    let binding = fixture.bind();
    let binding_path = fixture.dir.path().join("binding.json");
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    crewmoor::feedback::write_binding_ref(
        fixture.dir.path(),
        &binding.worker.context.instance,
        &binding_path,
    )
    .unwrap();
    // Stop stays local-only; SessionEnd and session-rejected halt forward slim compact envelopes.
    let stop =
        json!({"session_id":"native-worker","hook_event_name":"Stop","cwd":fixture.dir.path()});
    let stop_outcome = crewmoor::feedback::process_hook_event(
        "claude",
        fixture.dir.path(),
        &binding.worker.context.instance,
        &serde_json::to_vec(&stop).unwrap(),
        &Native,
    );
    assert!(stop_outcome.recorded);
    assert!(stop_outcome.forward_error.is_none());
    assert!(fixture.sends().is_empty(), "Stop must stay local-only");

    let ended = json!({"session_id":"native-worker","hook_event_name":"SessionEnd","cwd":fixture.dir.path()});
    let outcome = crewmoor::feedback::process_hook_event(
        "claude",
        fixture.dir.path(),
        &binding.worker.context.instance,
        &serde_json::to_vec(&ended).unwrap(),
        &Native,
    );
    assert!(outcome.recorded);
    assert!(outcome.forward_error.is_none());

    let rejected =
        json!({"session_id":"after-clear","hook_event_name":"Stop","cwd":fixture.dir.path()});
    let halt_outcome = crewmoor::feedback::process_hook_event(
        "claude",
        fixture.dir.path(),
        &binding.worker.context.instance,
        &serde_json::to_vec(&rejected).unwrap(),
        &Native,
    );
    assert!(!halt_outcome.recorded);
    assert!(halt_outcome.forward_error.is_none());

    let sends = fixture.sends();
    assert_eq!(sends.len(), 2);
    assert_readable_core_feedback(&sends[0], "SessionEnd", false);
    assert_readable_core_feedback(&sends[1], "Stop", true);
}

#[test]
fn core_custom_receiver_roles_use_current_constraints_for_codex_and_claude() {
    for (role, kind, content) in [
        (
            "builder",
            crewmoor::config::AgentKind::Codex,
            "Codex reminder",
        ),
        (
            "checker",
            crewmoor::config::AgentKind::Claude,
            "Claude reminder",
        ),
    ] {
        let mut fixture = Fixture::new();
        let registration = crewmoor::feedback::Registration {
            team: "core-message-test".into(),
            role: role.into(),
            task: "issue-64".into(),
            cwd: fixture.dir.path().into(),
            agent: kind,
            agent_version: Some("synthetic".into()),
            evidence: crewmoor::feedback::Evidence::Synthetic,
            native_session_id: Some(format!("native-{role}")),
        };
        fixture.config.worker.instance =
            crewmoor::feedback::register(fixture.dir.path(), registration)
                .unwrap()
                .instance;
        let path = fixture.config.team_config.as_ref().unwrap();
        let mut team: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        team["roles"][1]["role"] = json!(role);
        fs::write(path, team.to_string()).unwrap();
        crewmoor::team::update_constraint(fixture.dir.path(), role, content).unwrap();
        let binding = fixture.bind();
        let original = Message {
            to: role.into(),
            ..request()
        };
        let receipt = message::send(&binding, &original, &Native).unwrap();
        assert_eq!(receipt.envelope.recipient_constraints, content);
        assert_eq!(fixture.sends().len(), 1);
    }
}
fn assert_readable_core_feedback(send: &serde_json::Value, event: &str, halt: bool) {
    assert_eq!(send["terminal"], "t0");
    assert_eq!(send["force"], false);
    assert_eq!(send["wait"], false);
    assert!(send.get("if").is_none());
    let text = send["text"].as_str().unwrap();
    assert!(text.starts_with("【CrewMoor 系统通知】worker → dispatcher · "));
    assert!(!text.contains("── 角色约束 ──"));
    let fact_line = text.lines().last().unwrap().strip_prefix("事实：").unwrap();
    let fact: serde_json::Value = serde_json::from_str(fact_line).unwrap();
    assert_eq!(fact["record"]["event"], event);
    assert!(fact.get("task").is_none());
    assert!(fact.get("evidence").is_none());
    if halt {
        assert!(text.contains("停派（会话变化）"));
        assert!(text.contains("原绑定已保留"));
        assert_eq!(fact["system_halt_notification"], true);
    } else {
        assert!(text.contains("会话结束"));
        assert!(fact.get("system_halt_notification").is_none());
    }
}
#[test]
fn changed_native_terminal_or_core_identity_refuses_before_send() {
    for (field, value) in [
        ("address", json!("t-other")),
        ("created_ms", json!(99)),
        ("argv", json!(["/bin/false"])),
        ("pid", json!(0)),
        ("cwd", json!("/")),
    ] {
        let fixture = Fixture::new();
        let binding = fixture.bind();
        fixture.state.lock().unwrap()["t1"][field] = value;
        assert!(message::send(&binding, &request(), &Native).is_err());
        assert!(fixture.sends().is_empty());
    }
    for (field, value) in [
        ("core_id", json!("changed")),
        ("version", json!("different")),
    ] {
        let fixture = Fixture::new();
        let binding = fixture.bind();
        fixture.state.lock().unwrap()[field] = value;
        assert!(message::send(&binding, &request(), &Native).is_err());
        assert!(fixture.sends().is_empty());
    }
}
#[test]
fn native_rejection_lost_reply_and_invalid_acceptance_never_resend() {
    // "changed-after-send": worker terminal identity changes between send and the post-send
    // check in submitted(); route() already verified both ends before send, so this is the
    // conservative second check documented on submitted(). Error must be SUBMISSION_UNCONFIRMED.
    for mode in ["blocked", "lost", "missing-turn", "changed-after-send"] {
        let fixture = Fixture::new();
        let binding = fixture.bind();
        fixture.state.lock().unwrap()["mode"] = json!(mode);
        let error = message::send(&binding, &request(), &Native)
            .unwrap_err()
            .to_string();
        assert!(error.contains("unconfirmed"));
        assert!(error.contains("do not automatically resend"));
        assert_eq!(fixture.sends().len(), 1);
        if mode == "blocked" {
            assert!(error.contains("blocked"));
            assert!(error.contains("native dialog needs attention"));
        }
    }
}
#[test]
fn core_binding_needs_local_address_session_association_and_real_executable() {
    let fixture = Fixture::new();
    let original = serde_json::to_value(&fixture.config).unwrap();
    for (field, value) in [("core_id", json!(null)), ("core_version", json!(null))] {
        let mut config = original.clone();
        config[field] = value;
        assert!(Binding::bind(serde_json::from_value(config).unwrap(), &Native).is_err());
    }
    for (field, value) in [
        ("handle", json!("machine/t1")),
        ("handle", json!("alias")),
        ("agent_executable", json!(null)),
        ("agent_executable", json!("/bin/false")),
    ] {
        let mut config = original.clone();
        config["worker"][field] = value;
        assert!(Binding::bind(serde_json::from_value(config).unwrap(), &Native).is_err());
    }
    let context = fixture
        .dir
        .path()
        .join("instances")
        .join(&fixture.config.worker.instance)
        .join("context.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(&context).unwrap()).unwrap();
    value["registration"]["native_session_id"] = json!(null);
    fs::write(context, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(Binding::bind(serde_json::from_value(original).unwrap(), &Native).is_err());
    assert!(fixture.sends().is_empty());
}
#[test]
fn core_binding_accepts_only_the_fixed_child_environment_prefix_and_pins_its_full_argv() {
    let fixture = Fixture::new();
    for handle in ["t0", "t1"] {
        let mut argv = crewmoor::app::child_prefix(true);
        argv.extend([
            env!("CARGO_BIN_EXE_transport-fixture").to_owned(),
            "hold".into(),
        ]);
        fixture.state.lock().unwrap()[handle]["argv"] = json!(argv);
    }
    let binding = fixture.bind();
    message::send(&binding, &request(), &Native).unwrap();
    assert_eq!(fixture.sends().len(), 1);
    fixture.state.lock().unwrap()["t1"]["argv"][1] = json!("--ignore-environment");
    assert!(message::send(&binding, &request(), &Native).is_err());
    assert_eq!(fixture.sends().len(), 1);

    for change in ["unset", "program", "assignment", "feedback"] {
        let fixture = Fixture::new();
        let mut argv = crewmoor::app::child_prefix(true);
        match change {
            "unset" => {
                argv.remove(1);
            }
            "program" => {
                argv[0] = "/bin/true".into();
            }
            "assignment" => {
                argv.push("CODEX_THREAD_ID=wrong".into());
            }
            _ => {
                argv = crewmoor::app::child_prefix(false);
            }
        }
        argv.extend([
            env!("CARGO_BIN_EXE_transport-fixture").to_owned(),
            "hold".into(),
        ]);
        fixture.state.lock().unwrap()["t1"]["argv"] = json!(argv);
        let config =
            serde_json::from_value(serde_json::to_value(&fixture.config).unwrap()).unwrap();
        assert!(Binding::bind(config, &Native).is_err(), "{change}");
        assert!(fixture.sends().is_empty());
    }
}
#[test]
fn endpoint_never_starts_services_routes_remotely_or_forces_state() {
    let fixture = Fixture::new();
    for args in [
        strings(&["server", "start"]),
        strings(&["get", "elsewhere/t1"]),
        strings(&["send", "elsewhere/t1", "message"]),
        strings(&["kill", "t1"]),
    ] {
        assert!(Native.call(&fixture.config, &args).is_err());
    }
    let mut config: message::Config =
        serde_json::from_value(serde_json::to_value(&fixture.config).unwrap()).unwrap();
    config.socket = fixture.dir.path().join("absent.sock");
    assert!(Native.call(&config, &strings(&["get", "t1"])).is_err());
    assert!(!config.socket.exists());
    assert!(fixture.sends().is_empty());
}
#[test]
fn public_cli_core_binding_and_send_share_the_existing_message_entry() {
    let fixture = Fixture::new();
    let config = fixture.dir.path().join("config.json");
    let binding = fixture.dir.path().join("binding.json");
    let message = fixture.dir.path().join("request.json");
    fs::write(&config, serde_json::to_vec(&fixture.config).unwrap()).unwrap();
    fs::write(&message, serde_json::to_vec(&request()).unwrap()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args([
            "message",
            "bind",
            config.to_str().unwrap(),
            binding.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let result = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args([
            "message",
            "send",
            binding.to_str().unwrap(),
            message.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(receipt["transport"], "accepted");
    assert_eq!(fixture.sends().len(), 1);
}

/// Synthetic App-core metadata around real owned Rust fixture processes.
fn guarded_launch_argv(fixture: &Fixture, peer: &crewmoor::message::Peer) -> Vec<String> {
    let context: crewmoor::feedback::Context = serde_json::from_slice(
        &fs::read(
            fixture
                .dir
                .path()
                .join("instances")
                .join(&peer.instance)
                .join("context.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let root = fixture
        .dir
        .path()
        .join(format!("guard-{}", context.registration.role));
    fs::create_dir(&root).unwrap();
    let mut config: crewmoor::config::Config = serde_json::from_value(json!({
        "team":context.registration.team,"role":context.registration.role,"runtime":"core",
        "cwd":fixture.dir.path(),"store":fixture.dir.path(),"runtime_binary":"/bin/false",
        "runtime_version":"synthetic","agent":context.registration.agent,
        "agent_executable":peer.agent_executable,"agent_version":"synthetic",
        "feedback_registry":fixture.dir.path(),"feedback_instance":peer.instance
    }))
    .unwrap();
    config.tool_guard = Some(
        crewmoor::tool_policy::prepare(
            &config,
            &rule_selection::policy(fixture.dir.path(), &context.registration.agent),
            &root,
            &context,
        )
        .unwrap(),
    );
    crewmoor::app::child_argv(&config)
}
#[test]
fn guarded_codex_and_claude_bind_through_public_core_entry_and_pin_all_rule_assignments() {
    let fixture = Fixture::new();
    for peer in [&fixture.config.dispatcher, &fixture.config.worker] {
        let argv = guarded_launch_argv(&fixture, peer);
        fixture.state.lock().unwrap()[&peer.handle]["argv"] = json!(argv);
    }
    let binding = fixture.bind();
    message::send(&binding, &request(), &Native).unwrap();
    assert_eq!(fixture.sends().len(), 1);
    let index = crewmoor::app::child_prefix(true).len();
    fixture.state.lock().unwrap()["t1"]["argv"][index] =
        json!("TOOL_RULE_HOOK_RULES=/different/rules.json");
    assert!(message::send(&binding, &request(), &Native).is_err());
    assert_eq!(fixture.sends().len(), 1);
}
fn rejects_core_guard_argv(fixture: &Fixture, argv: Vec<String>, change: &str) {
    fixture.state.lock().unwrap()["t1"]["argv"] = json!(argv);
    let config = serde_json::from_value(serde_json::to_value(&fixture.config).unwrap()).unwrap();
    assert!(Binding::bind(config, &Native).is_err(), "{change}");
}
#[test]
fn core_guard_prefix_rejects_unrelated_partial_duplicate_or_reordered_assignments() {
    let fixture = Fixture::new();
    let original = guarded_launch_argv(&fixture, &fixture.config.worker);
    let index = crewmoor::app::child_prefix(true).len();
    for change in [
        "unknown",
        "missing",
        "duplicate",
        "reordered",
        "extra",
        "no-fixed-prefix",
    ] {
        let mut argv = original.clone();
        match change {
            "unknown" => argv[index] = "LD_PRELOAD=/unrelated.so".into(),
            "missing" => {
                argv.remove(index + 1);
            }
            "duplicate" => argv[index + 1] = argv[index].clone(),
            "reordered" => argv.swap(index, index + 1),
            "extra" => argv.insert(index + 3, "CODEX_THREAD_ID=wrong".into()),
            _ => {
                argv.drain(..index);
            }
        }
        rejects_core_guard_argv(&fixture, argv, change);
    }
    assert!(fixture.sends().is_empty());
}
#[test]
fn core_guard_prefix_rejects_malformed_values_and_still_checks_the_agent_executable() {
    let fixture = Fixture::new();
    let original = guarded_launch_argv(&fixture, &fixture.config.worker);
    let index = crewmoor::app::child_prefix(true).len();
    for change in [
        "relative-rules",
        "relative-context",
        "bad-verifier",
        "other-verifier-mode",
        "relative-verifier",
        "wrong-verifier-args",
        "wrong-executable",
    ] {
        let mut argv = original.clone();
        match change {
            "relative-rules" => argv[index] = "TOOL_RULE_HOOK_RULES=relative.json".into(),
            "relative-context" => argv[index + 1] = "TOOL_RULE_HOOK_CONTEXT=relative.json".into(),
            "bad-verifier" => argv[index + 2] = "TOOL_RULE_HOOK_VERIFY=invalid JSON".into(),
            "other-verifier-mode" => {
                argv[index + 2] = format!(
                    "TOOL_RULE_HOOK_VERIFY={}",
                    json!([env!("CARGO_BIN_EXE_crewmoor"), "tool-policy", "hook"])
                )
            }
            "relative-verifier" => {
                argv[index + 2] = format!(
                    "TOOL_RULE_HOOK_VERIFY={}",
                    json!(["crewmoor", "tool-policy", "verify"])
                )
            }
            "wrong-verifier-args" => {
                argv[index + 2] = format!(
                    "TOOL_RULE_HOOK_VERIFY={}",
                    json!([
                        env!("CARGO_BIN_EXE_crewmoor"),
                        "tool-policy",
                        "verify",
                        "extra"
                    ])
                )
            }
            _ => argv[index + 3] = "/bin/false".into(),
        }
        rejects_core_guard_argv(&fixture, argv, change);
    }
    assert!(fixture.sends().is_empty());
}
#[path = "support/agy_hook.rs"]
mod agy_hook;

struct ShortWindow;
impl Transport for ShortWindow {
    fn call(
        &self,
        config: &message::Config,
        args: &[String],
    ) -> crewmoor::Result<serde_json::Value> {
        Native.call(config, args)
    }
    fn claim_window(&self) -> std::time::Duration {
        std::time::Duration::from_millis(30)
    }
}

#[test]
fn core_working_receiver_queues_behind_the_native_working_gate() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    {
        let mut state = fixture.state.lock().unwrap();
        state["t1"]["reported"] = serde_json::json!(true);
        state["t1"]["status"] = serde_json::json!({"app":"agy","state":"working"});
    }
    let message = Message {
        id: "core-queued-1".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        reply_to: None,
        content: "synthetic business body core".into(),
    };
    let receipt = message::send(&binding, &message, &ShortWindow).unwrap();
    assert_eq!(receipt.transport, "ticket-queued");
    let sends = fixture.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0]["if"], "working");
    let ticket = sends[0]["text"].as_str().unwrap();
    let output = agy_hook::callback(
        fixture.dir.path(),
        &binding.worker.context.instance,
        "native-worker",
        ticket,
    );
    let text = output["injectSteps"][0]["userMessage"].as_str().unwrap();
    assert_eq!(text, receipt.envelope.render().unwrap());
}

#[test]
fn core_exchange_enforces_single_wall_clock_deadline_against_slow_drip_and_eof() {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("slow.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        // First connection: slow-drip 1 byte every 30ms without newline for ~600ms.
        let (mut stream, _) = listener.accept().unwrap();
        let mut req = String::new();
        let _ = BufReader::new(&stream).read_line(&mut req);
        for _ in 0..20 {
            if stream.write_all(b"{").is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        // Second connection: immediate EOF without newline.
        if let Ok((stream, _)) = listener.accept() {
            drop(stream);
        }
    });
    assert!(
        crewmoor::app::exchange_within(&socket, "server.status", json!({}), Duration::ZERO)
            .is_err()
    );
    let started = Instant::now();
    let err = crewmoor::app::exchange_within(
        &socket,
        "server.status",
        json!({}),
        Duration::from_millis(120),
    )
    .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "slow drip exceeded single wall deadline: {:?} ({err})",
        started.elapsed()
    );
    assert!(
        crewmoor::app::exchange_within(
            &socket,
            "server.status",
            json!({}),
            Duration::from_secs(1),
        )
        .is_err()
    );
    server.join().unwrap();
}

#[test]
fn core_halt_to_dispatcher_succeeds_after_worker_session_rejection() {
    let fixture = Fixture::new();
    let binding = fixture.bind();
    let changed = json!({
        "session_id": "worker-after-clear",
        "cwd": fixture.dir.path(),
        "hook_event_name": "Stop",
    });
    assert!(
        crewmoor::feedback::ingest(
            fixture.dir.path(),
            &binding.worker.context.instance,
            &crewmoor::config::AgentKind::Codex,
            &serde_json::to_vec(&changed).unwrap(),
        )
        .is_err()
    );
    let halt = Message {
        id: "halt-core-1".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        reply_to: None,
        content: "worker session changed".into(),
    };
    let receipt = message::send_halt_to_dispatcher(&binding, &halt, &Native).unwrap();
    assert_eq!(receipt.transport, "accepted");
    assert!(receipt.native_turn.is_some());
    assert_eq!(fixture.sends().len(), 1);
}

#[test]
fn core_terminal_rejects_embedded_nul_and_paste_end_before_submission() {
    let fixture = Fixture::new();
    let binding = fixture.bind();
    let nul = Message {
        id: "core-nul".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        reply_to: None,
        content: "a\0b".into(),
    };
    let nul_err = message::send(&binding, &nul, &Native)
        .unwrap_err()
        .to_string();
    assert!(!nul_err.starts_with(message::SUBMISSION_UNCONFIRMED));
    assert!(fixture.sends().is_empty());

    let paste_end = Message {
        id: "core-paste".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        reply_to: None,
        content: "a\x1b[201~b".into(),
    };
    let paste_err = message::send(&binding, &paste_end, &Native)
        .unwrap_err()
        .to_string();
    assert!(!paste_err.starts_with(message::SUBMISSION_UNCONFIRMED));
    assert!(fixture.sends().is_empty());
}

#[test]
fn core_compact_cli_distinguishes_native_blocked_from_lost_reply() {
    let fixture = Fixture::new();
    let binding = fixture.bind();
    let binding_path = fixture.dir.path().join("core-binding.json");
    let message_path = fixture.dir.path().join("core-message.json");
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    fs::write(&message_path, serde_json::to_vec(&request()).unwrap()).unwrap();
    let bp = binding_path.to_str().unwrap();
    let mp = message_path.to_str().unwrap();

    fixture.state.lock().unwrap()["mode"] = json!("blocked");
    let compact = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["message", "send", "--compact", bp, mp])
        .output()
        .unwrap();
    assert!(!compact.status.success());
    let err = String::from_utf8(compact.stderr).unwrap();
    assert!(err.contains("已拒绝 · 目标终端等待确认对话框"), "{err}");
    assert!(err.contains("native dialog needs attention"), "{err}");
    assert!(!err.contains("结果未确认"), "{err}");

    let legacy = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["message", "send", "--json", bp, mp])
        .output()
        .unwrap();
    assert!(!legacy.status.success());
    let legacy_err = String::from_utf8(legacy.stderr).unwrap();
    assert!(
        legacy_err.contains(message::SUBMISSION_UNCONFIRMED),
        "{legacy_err}"
    );
    assert!(
        legacy_err.contains("do not automatically resend"),
        "{legacy_err}"
    );

    fixture.state.lock().unwrap()["mode"] = json!("lost");
    let lost = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["message", "send", "--compact", bp, mp])
        .output()
        .unwrap();
    assert!(!lost.status.success());
    let lost_err = String::from_utf8(lost.stderr).unwrap();
    assert!(lost_err.contains("结果未确认"), "{lost_err}");
    assert!(lost_err.contains("切勿自动重发"), "{lost_err}");
}

#[test]
fn core_antigravity_reply_delivers_roles_body_and_reply_to_in_single_hook_injection() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    {
        let mut state = fixture.state.lock().unwrap();
        state["t1"]["reported"] = json!(true);
        state["t1"]["status"] = json!({"app": "agy", "state": "working"});
    }
    let reply = Message {
        id: "reply-core-77".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        reply_to: Some("req-core-77".into()),
        content: "核心回复\n含换行与\\反斜杠与\x1b[201~原文".into(),
    };
    let receipt = message::send(&binding, &reply, &ShortWindow).unwrap();
    assert_eq!(receipt.transport, "ticket-queued");
    let sends = fixture.sends();
    assert_eq!(sends.len(), 1);
    let ticket = sends[0]["text"].as_str().unwrap();
    assert!(ticket.starts_with("CM-"));
    assert!(!ticket.contains("核心回复"));

    let output = agy_hook::callback(
        fixture.dir.path(),
        &binding.worker.context.instance,
        "native-worker",
        ticket,
    );
    let steps = output["injectSteps"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    let text = steps[0]["userMessage"].as_str().unwrap();
    assert_eq!(text, receipt.envelope.render().unwrap());
    assert!(text.starts_with("【CrewMoor】dispatcher → worker\n"));
    assert!(text.contains("团队 core-message-test · 消息 reply-core-77 · 回复 req-core-77"));
    assert!(text.contains(&reply.content));
}

struct CoreLimits {
    rpc: std::time::Duration,
    window: std::time::Duration,
}
impl Transport for CoreLimits {
    fn call(
        &self,
        config: &message::Config,
        args: &[String],
    ) -> crewmoor::Result<serde_json::Value> {
        message::Bounded::new(self.rpc).call(config, args)
    }
    fn claim_window(&self) -> std::time::Duration {
        self.window
    }
}

struct BreakSocketOnSend;
impl Transport for BreakSocketOnSend {
    fn call(
        &self,
        config: &message::Config,
        args: &[String],
    ) -> crewmoor::Result<serde_json::Value> {
        if args.first().map(String::as_str) == Some("send") {
            let mut broken: message::Config =
                serde_json::from_value(serde_json::to_value(config)?)?;
            broken.socket = config.socket.with_extension("missing");
            return Native.call(&broken, args);
        }
        Native.call(config, args)
    }
}

fn pending_ticket_files(registry: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = fs::read_dir(registry.join(message::antigravity::TICKET_DIRECTORY)) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("pending"))
        .collect()
}

struct CoreTimeoutThenHook {
    rpc: std::time::Duration,
    window: std::time::Duration,
    instance: String,
    deliver: std::cell::RefCell<Option<std::thread::JoinHandle<(String, serde_json::Value)>>>,
}
impl CoreTimeoutThenHook {
    fn spawn_late_hook(&self, registry: std::path::PathBuf, ticket: String) {
        let instance = self.instance.clone();
        let handle = std::thread::spawn(move || {
            let reply = agy_hook::callback(&registry, &instance, "native-worker", &ticket);
            (ticket, reply)
        });
        self.deliver.replace(Some(handle));
    }
}
impl Transport for CoreTimeoutThenHook {
    fn call(
        &self,
        config: &message::Config,
        args: &[String],
    ) -> crewmoor::Result<serde_json::Value> {
        let result = message::Bounded::new(self.rpc).call(config, args);
        if is_postwrite_send(&result, args) {
            self.spawn_late_hook(config.feedback_registry.clone(), args[2].clone());
        }
        result
    }
    fn claim_window(&self) -> std::time::Duration {
        self.window
    }
}
fn is_postwrite_send(result: &crewmoor::Result<serde_json::Value>, args: &[String]) -> bool {
    result
        .as_ref()
        .is_err_and(|error| error.is::<crewmoor::app::PostWriteError>())
        && args.first().map(String::as_str) == Some("send")
}

#[test]
fn core_postwrite_timeout_converges_to_hook_injected_when_claimed_in_window() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    set_antigravity_status(&fixture, "idle");
    fixture.state.lock().unwrap()["send_delay_ms"] = json!(400);

    let msg = request();
    let transport = CoreTimeoutThenHook {
        rpc: std::time::Duration::from_millis(100),
        window: std::time::Duration::from_secs(3),
        instance: binding.worker.context.instance.clone(),
        deliver: std::cell::RefCell::new(None),
    };
    let receipt = message::send(&binding, &msg, &transport).unwrap();
    assert_eq!(receipt.transport, "hook-injected");
    let sends = fixture.sends();
    assert_eq!(sends.len(), 1);
    let (ticket, output) = transport.deliver.take().unwrap().join().unwrap();
    assert_eq!(sends[0]["text"], ticket);
    assert!(output.get("terminationBehavior").is_none());
    let text = output["injectSteps"][0]["userMessage"].as_str().unwrap();
    assert_eq!(text, receipt.envelope.render().unwrap());
    assert!(pending_ticket_files(fixture.dir.path()).is_empty());
}

#[test]
fn core_invalid_error_envelopes_keep_pending_ticket_for_late_hook_delivery() {
    for mode in ["null-error", "both-result-and-error"] {
        let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
        let binding = fixture.bind();
        set_antigravity_status(&fixture, "idle");
        fixture.state.lock().unwrap()["mode"] = json!(mode);

        let msg = request();
        let error = message::send(&binding, &msg, &ShortWindow)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with(message::SUBMISSION_UNCONFIRMED),
            "{mode}: {error}"
        );
        assert!(!error.contains("ticket revoked"), "{mode}: {error}");
        assert!(!error.contains("task not released"), "{mode}: {error}");

        let ticket = fixture.sends()[0]["text"].as_str().unwrap().to_owned();
        let token = ticket.strip_prefix("CM-").unwrap();
        let pending = fixture
            .dir
            .path()
            .join(message::antigravity::TICKET_DIRECTORY)
            .join(format!("{token}.pending"));
        assert!(pending.exists(), "{mode}: pending ticket must remain");

        let output = agy_hook::callback(
            fixture.dir.path(),
            &binding.worker.context.instance,
            "native-worker",
            &ticket,
        );
        assert!(output.get("terminationBehavior").is_none(), "{output}");
        let text = output["injectSteps"][0]["userMessage"].as_str().unwrap();
        assert!(text.contains(&msg.content), "{text}");
        assert!(!pending.exists());
    }
}

#[test]
fn core_postwrite_timeout_past_window_keeps_pending_ticket_for_late_hook_delivery() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    set_antigravity_status(&fixture, "idle");
    fixture.state.lock().unwrap()["send_delay_ms"] = json!(350);

    let msg = request();
    let transport = CoreLimits {
        rpc: std::time::Duration::from_millis(100),
        window: std::time::Duration::from_millis(50),
    };
    let error = message::send(&binding, &msg, &transport)
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with(message::SUBMISSION_UNCONFIRMED),
        "{error}"
    );
    assert!(error.contains("do not automatically resend"), "{error}");
    assert!(!error.contains("ticket revoked"), "{error}");
    assert!(!error.contains("task not released"), "{error}");

    let compact = message::format_send_error(&msg, &error);
    assert!(compact.contains("结果未确认"), "{compact}");
    assert!(compact.contains("切勿自动重发"), "{compact}");
    assert!(!compact.contains("已拒绝"), "{compact}");
    assert!(!compact.contains("ticket revoked"), "{compact}");
    assert!(!compact.contains("task not released"), "{compact}");

    let sends = fixture.sends();
    assert_eq!(sends.len(), 1);
    let ticket = sends[0]["text"].as_str().unwrap();
    let token = ticket.strip_prefix("CM-").unwrap();
    let pending = fixture
        .dir
        .path()
        .join(message::antigravity::TICKET_DIRECTORY)
        .join(format!("{token}.pending"));
    assert!(
        pending.exists(),
        "pending ticket must survive post-write timeout"
    );

    let output = agy_hook::callback(
        fixture.dir.path(),
        &binding.worker.context.instance,
        "native-worker",
        ticket,
    );
    assert!(output.get("terminationBehavior").is_none(), "{output}");
    assert!(!output.to_string().contains("CrewMoor task unavailable"));
    let text = output["injectSteps"][0]["userMessage"].as_str().unwrap();
    assert!(
        text.starts_with("【CrewMoor】dispatcher → worker\n"),
        "{text}"
    );
    assert!(text.contains(&msg.content), "{text}");
    assert!(!pending.exists());
}

#[test]
fn core_bounded_postwrite_timeout_returns_promptly_and_keeps_pending_ticket() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    set_antigravity_status(&fixture, "idle");
    fixture.state.lock().unwrap()["send_delay_ms"] = json!(350);

    let started = std::time::Instant::now();
    let bounded = message::Bounded::new(std::time::Duration::from_millis(120));
    let error = message::send(&binding, &request(), &bounded)
        .unwrap_err()
        .to_string();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "bounded post-write timeout must not wait beyond budget: {:?}",
        started.elapsed()
    );
    assert!(
        error.starts_with(message::SUBMISSION_UNCONFIRMED),
        "{error}"
    );
    assert!(!error.contains("task not released"), "{error}");

    let ticket = fixture.sends()[0]["text"].as_str().unwrap().to_owned();
    let output = agy_hook::callback(
        fixture.dir.path(),
        &binding.worker.context.instance,
        "native-worker",
        &ticket,
    );
    assert!(output.get("terminationBehavior").is_none(), "{output}");
    assert!(output["injectSteps"][0]["userMessage"].as_str().is_some());
}

#[test]
fn core_missing_turn_receipt_keeps_pending_ticket_and_reports_unconfirmed() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    set_antigravity_status(&fixture, "idle");
    fixture.state.lock().unwrap()["mode"] = json!("missing-turn");

    let error = message::send(&binding, &request(), &ShortWindow)
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with(message::SUBMISSION_UNCONFIRMED),
        "{error}"
    );
    assert!(!error.contains("task not released"), "{error}");
    let ticket = fixture.sends()[0]["text"].as_str().unwrap().to_owned();
    let output = agy_hook::callback(
        fixture.dir.path(),
        &binding.worker.context.instance,
        "native-worker",
        &ticket,
    );
    assert!(output.get("terminationBehavior").is_none(), "{output}");
    assert!(output["injectSteps"][0]["userMessage"].as_str().is_some());
}

#[test]
fn core_prewrite_connect_failure_and_jsonrpc_refusals_revoke_pending_ticket() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    set_antigravity_status(&fixture, "idle");

    let connect_err = message::send(&binding, &request(), &BreakSocketOnSend)
        .unwrap_err()
        .to_string();
    assert!(
        !connect_err.starts_with(message::SUBMISSION_UNCONFIRMED),
        "{connect_err}"
    );
    assert!(connect_err.contains("task not released"), "{connect_err}");
    assert!(fixture.sends().is_empty());
    assert!(pending_ticket_files(fixture.dir.path()).is_empty());

    for (mode, expected) in [
        ("blocked", "native dialog needs attention"),
        ("status-mismatch", "terminal status changed"),
    ] {
        fixture.state.lock().unwrap()["mode"] = json!(mode);
        let err = message::send(&binding, &request(), &ShortWindow)
            .unwrap_err()
            .to_string();
        assert!(!err.starts_with(message::SUBMISSION_UNCONFIRMED), "{err}");
        assert!(err.contains(expected), "{err}");
        assert!(err.contains("task not released"), "{err}");
        assert!(pending_ticket_files(fixture.dir.path()).is_empty());
    }
}
