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
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "literal JSON quote \" newline\n中文 $(no shell)".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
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
    assert!(binding.worker.tui_terminal_id().is_none());
    let original = request();
    let receipt = message::send(&binding, &original, &Native).unwrap();
    assert_eq!(receipt.transport, "accepted");
    assert_eq!(receipt.native_turn, Some(0));
    let reply = Message {
        id: "core-reply-1".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some("core-request-1".into()),
        content: "Agent-authored synthetic reply".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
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
        config["host_spec"][field] = value;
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
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "synthetic business body core".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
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
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "worker session changed".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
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
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "a\0b".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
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
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "a\x1b[201~b".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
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
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some("req-core-77".into()),
        content: "核心回复\n含换行与\\反斜杠与\x1b[201~原文".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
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

fn backdate_pending(path: &std::path::Path, age_ms: u64) {
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let created = doc["created_ms"].as_u64().unwrap();
    doc["created_ms"] = json!(created.saturating_sub(age_ms));
    fs::write(path, serde_json::to_vec(&doc).unwrap()).unwrap();
}

fn write_binding_file(fixture: &Fixture, binding: &Binding, name: &str) -> std::path::PathBuf {
    let path = fixture.dir.path().join(name);
    fs::write(&path, serde_json::to_vec(binding).unwrap()).unwrap();
    path
}

fn run_cli_with_env(args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_crewmoor"));
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn core_send_timeout_override_maps_read_timeout_and_records_timeout_receipt() {
    assert!(message::core_send_timeout().unwrap() >= std::time::Duration::from_secs(75));
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    set_antigravity_status(&fixture, "idle");
    let binding_path = write_binding_file(&fixture, &binding, "timeout-binding.json");
    let msg = Message {
        id: "-issue-135-timeout".into(),
        ..request()
    };
    let msg_path = fixture.dir.path().join("timeout-msg.json");
    fs::write(&msg_path, serde_json::to_vec(&msg).unwrap()).unwrap();

    // Delay exceeds explicit 150ms override -> explicit TimedOut error (no raw os error 11),
    // keeps `.pending` ticket, and records `failure_kind = "timeout"` in receipts.
    fixture.state.lock().unwrap()["send_delay_ms"] = json!(400);
    let out = run_cli_with_env(
        &[
            "message",
            "send",
            "--compact",
            binding_path.to_str().unwrap(),
            msg_path.to_str().unwrap(),
        ],
        &[(message::CORE_SEND_TIMEOUT_ENV, "150")],
    );
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("core RPC terminal.send timed out after 150ms waiting for response"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("Resource temporarily unavailable"),
        "{stderr}"
    );
    assert!(!stderr.contains("os error 11"), "{stderr}");

    let pending = pending_ticket_files(fixture.dir.path());
    assert_eq!(pending.len(), 1);
    let report = message::query(&binding_path, &binding, "-issue-135-timeout").unwrap();
    assert_eq!(report.delivery.status, "unconfirmed");
    assert_eq!(report.delivery.failure_kind.as_deref(), Some("timeout"));

    // Now reconcile via CLI after aging past draft_wait (>= 65s): supports `--` for `-`-prefixed ID.
    backdate_pending(&pending[0], 70_000);
    let rec = run_cli_with_env(
        &[
            "message",
            "reconcile",
            "--compact",
            "--",
            binding_path.to_str().unwrap(),
            "-issue-135-timeout",
        ],
        &[],
    );
    assert!(
        rec.status.success(),
        "{}",
        String::from_utf8_lossy(&rec.stderr)
    );
    let stdout = String::from_utf8(rec.stdout).unwrap();
    assert!(stdout.contains("已安全撤销孤儿票据"), "{stdout}");
    assert!(stdout.contains("回执已记录"), "{stdout}");
    assert!(pending_ticket_files(fixture.dir.path()).is_empty());

    // Query preserves historical unconfirmed fact while surfacing `ticket_revoked`.
    let after = message::query(&binding_path, &binding, "-issue-135-timeout").unwrap();
    assert_eq!(after.delivery.status, "ticket_revoked");
    assert!(after.delivery.had_unconfirmed);
    assert_eq!(after.delivery.receipts.len(), 2);
    let compact_query = message::format_query_compact(&after);
    assert!(compact_query.contains("历史未确认"), "{compact_query}");

    // At-most-once: late Hook arrival for the cancelled ticket terminates without releasing body.
    let ticket = fixture.sends()[0]["text"].as_str().unwrap().to_owned();
    let late = agy_hook::callback(
        fixture.dir.path(),
        &binding.worker.context.instance,
        "native-worker",
        &ticket,
    );
    assert_eq!(late["terminationBehavior"], "terminate");
}

#[test]
fn core_send_succeeds_when_delay_fits_within_configured_timeout() {
    let fixture = Fixture::new();
    let binding = fixture.bind();
    let binding_path = write_binding_file(&fixture, &binding, "ok-binding.json");
    let msg_path = fixture.dir.path().join("ok-msg.json");
    fs::write(&msg_path, serde_json::to_vec(&request()).unwrap()).unwrap();
    fixture.state.lock().unwrap()["send_delay_ms"] = json!(80);

    let out = run_cli_with_env(
        &[
            "message",
            "send",
            "--json",
            binding_path.to_str().unwrap(),
            msg_path.to_str().unwrap(),
        ],
        &[(message::CORE_SEND_TIMEOUT_ENV, "2000")],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let receipt: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(receipt["transport"], "accepted");
}

fn plant_orphan_ticket(
    fixture: &Fixture,
    binding: &Binding,
    id: &str,
    age_ms: u64,
) -> (std::path::PathBuf, String) {
    set_antigravity_status(fixture, "working");
    let msg = Message {
        id: id.into(),
        ..request()
    };
    let receipt = message::send(binding, &msg, &ShortWindow).unwrap();
    assert_eq!(receipt.transport, "ticket-queued");
    let ticket = fixture.sends().last().unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = ticket.strip_prefix("CM-").unwrap();
    let path = fixture
        .dir
        .path()
        .join(message::antigravity::TICKET_DIRECTORY)
        .join(format!("{token}.pending"));
    if age_ms > 0 {
        backdate_pending(&path, age_ms);
    }
    (path, ticket)
}

#[test]
fn core_reconcile_refuses_unsafe_states_and_handles_done_and_readonly_audit() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    let binding_path = write_binding_file(&fixture, &binding, "rec-binding.json");

    // Missing ticket directory / missing ticket fails cleanly.
    let no_dir_err = message::reconcile(&binding_path, &binding, "missing-1", &Native)
        .unwrap_err()
        .to_string();
    assert!(
        no_dir_err.contains("no pending Antigravity ticket"),
        "{no_dir_err}"
    );

    let (pending_path, _ticket) = plant_orphan_ticket(&fixture, &binding, "rec-guard-1", 0);

    // Fresh ticket (< 65s) is refused.
    let fresh = message::reconcile(&binding_path, &binding, "rec-guard-1", &Native)
        .unwrap_err()
        .to_string();
    assert!(fresh.contains("draft_wait"), "{fresh}");
    assert!(pending_path.exists());

    backdate_pending(&pending_path, 70_000);

    // Working, blocked, unknown, unreported, and non-live states are all refused.
    for (reported, state, term_state, needle) in [
        (true, "working", "live", "working"),
        (true, "blocked", "live", "blocked"),
        (true, "mystery", "live", "unknown"),
        (false, "idle", "live", "no native status report"),
        (true, "idle", "finished", "not live"),
    ] {
        {
            let mut doc = fixture.state.lock().unwrap();
            doc["t1"]["state"] = json!(term_state);
            doc["t1"]["reported"] = json!(reported);
            doc["t1"]["status"] = json!({"app": "agy", "state": state});
        }
        let err = message::reconcile(&binding_path, &binding, "rec-guard-1", &Native)
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{state}: {err}");
        assert!(pending_path.exists());
    }

    // Restore live + done; active PreInvocation still refuses.
    {
        let mut doc = fixture.state.lock().unwrap();
        doc["t1"]["state"] = json!("live");
        doc["t1"]["reported"] = json!(true);
        doc["t1"]["status"] = json!({"app": "agy", "state": "done"});
    }
    assert_eq!(
        agy_hook::callback(
            fixture.dir.path(),
            &binding.worker.context.instance,
            "native-worker",
            "ordinary prompt"
        ),
        json!({})
    );
    let active_err = message::reconcile(&binding_path, &binding, "rec-guard-1", &Native)
        .unwrap_err()
        .to_string();
    assert!(active_err.contains("PreInvocation"), "{active_err}");
    assert!(pending_path.exists());

    // Record idle Stop to clear in-flight PreInvocation.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let stop = json!({
        "conversationId": "native-worker",
        "cwd": fixture.dir.path().canonicalize().unwrap(),
        "hookEventName": "Stop",
        "fullyIdle": true
    });
    let outcome = crewmoor::feedback::process_hook_event(
        "antigravity",
        fixture.dir.path(),
        &binding.worker.context.instance,
        &serde_json::to_vec(&stop).unwrap(),
        &Native,
    );
    assert!(outcome.recorded);

    // Read-only binding directory: ticket is still atomically revoked, receipt_recorded=false.
    use std::os::unix::fs::PermissionsExt;
    let ro_dir = fixture.dir.path().join("readonly-binding");
    fs::create_dir(&ro_dir).unwrap();
    let ro_binding = ro_dir.join("binding.json");
    fs::write(&ro_binding, serde_json::to_vec(&binding).unwrap()).unwrap();
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let out = run_cli_with_env(
        &[
            "message",
            "reconcile",
            "--json",
            ro_binding.to_str().unwrap(),
            "rec-guard-1",
        ],
        &[],
    );
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["terminal_state"], "done");
    assert_eq!(doc["receipt_recorded"], false);
    assert!(doc["receipt_error"].as_str().is_some());
    assert!(!pending_path.exists());
    let report: message::ReconcileReport = message::ReconcileReport {
        team: binding.team.clone(),
        message_id: "rec-guard-1".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        recipient_instance: binding.worker.context.instance.clone(),
        expected_conversation_id: "native-worker".into(),
        handle: "t1".into(),
        ticket_token: "a".repeat(32),
        created_ms: 1,
        revoked_ms: 70_001,
        elapsed_ms: 70_000,
        required_wait_ms: 65_000,
        terminal_state: "done".into(),
        receipt_recorded: false,
        receipt_error: Some("ro".into()),
        note: "test",
    };
    assert!(message::format_reconcile_compact(&report).contains("回执未写入"));
}

struct RaceOnGet<F> {
    action: std::cell::RefCell<Option<F>>,
}
impl<F: FnOnce()> Transport for RaceOnGet<F> {
    fn call(
        &self,
        config: &message::Config,
        args: &[String],
    ) -> crewmoor::Result<serde_json::Value> {
        let reply = Native.call(config, args)?;
        if args.first().map(String::as_str) == Some("get")
            && let Some(action) = self.action.borrow_mut().take()
        {
            action();
        }
        Ok(reply)
    }
}

#[test]
fn core_reconcile_detects_concurrent_claim_ambiguity_and_halted_session() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    let binding_path = write_binding_file(&fixture, &binding, "race-binding.json");

    // 1. Multiple pending tickets for same message_id -> refused as ambiguous.
    let (p1, _) = plant_orphan_ticket(&fixture, &binding, "dup-id", 70_000);
    let (p2, _) = plant_orphan_ticket(&fixture, &binding, "dup-id", 70_000);
    set_antigravity_status(&fixture, "idle");
    let dup_err = message::reconcile(&binding_path, &binding, "dup-id", &Native)
        .unwrap_err()
        .to_string();
    assert!(dup_err.contains("multiple pending"), "{dup_err}");
    fs::remove_file(p1).unwrap();
    fs::remove_file(p2).unwrap();

    // 2. Concurrent Hook injection during verify -> stopped by in-flight PreInvocation (or concurrent claim), never revoked.
    let (p_inj, t_inj) = plant_orphan_ticket(&fixture, &binding, "race-inj", 70_000);
    set_antigravity_status(&fixture, "idle");
    let reg = fixture.dir.path().to_path_buf();
    let inst = binding.worker.context.instance.clone();
    let race_inj = RaceOnGet {
        action: std::cell::RefCell::new(Some(move || {
            let reply = agy_hook::callback(&reg, &inst, "native-worker", &t_inj);
            assert!(reply["injectSteps"].is_array());
        })),
    };
    let inj_err = message::reconcile(&binding_path, &binding, "race-inj", &race_inj)
        .unwrap_err()
        .to_string();
    assert!(inj_err.contains("PreInvocation"), "{inj_err}");
    assert!(!p_inj.exists());

    // Clear the turn started by the injected ticket so subsequent checks run cleanly.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let stop = json!({
        "conversationId": "native-worker",
        "cwd": fixture.dir.path().canonicalize().unwrap(),
        "hookEventName": "Stop",
        "fullyIdle": true
    });
    assert!(
        crewmoor::feedback::process_hook_event(
            "antigravity",
            fixture.dir.path(),
            &binding.worker.context.instance,
            &serde_json::to_vec(&stop).unwrap(),
            &Native,
        )
        .recorded
    );

    // 2b. Concurrent .pending -> .injected settlement without writing invocation -> reports already claimed and injected.
    let (p_inj2, _) = plant_orphan_ticket(&fixture, &binding, "race-inj-2", 70_000);
    set_antigravity_status(&fixture, "idle");
    let p_inj2_clone = p_inj2.clone();
    let race_inj2 = RaceOnGet {
        action: std::cell::RefCell::new(Some(move || {
            fs::rename(&p_inj2_clone, p_inj2_clone.with_extension("injected")).unwrap();
        })),
    };
    let inj2_err = message::reconcile(&binding_path, &binding, "race-inj-2", &race_inj2)
        .unwrap_err()
        .to_string();
    assert!(
        inj2_err.contains("already claimed and injected"),
        "{inj2_err}"
    );

    // 3. Concurrent external removal -> reports disappeared concurrently.
    let (p_gone, _) = plant_orphan_ticket(&fixture, &binding, "race-gone", 70_000);
    set_antigravity_status(&fixture, "idle");
    let p_gone_clone = p_gone.clone();
    let race_gone = RaceOnGet {
        action: std::cell::RefCell::new(Some(move || {
            fs::remove_file(&p_gone_clone).unwrap();
        })),
    };
    let gone_err = message::reconcile(&binding_path, &binding, "race-gone", &race_gone)
        .unwrap_err()
        .to_string();
    assert!(gone_err.contains("disappeared concurrently"), "{gone_err}");

    // 4. Concurrent refusal -> reports already settled concurrently.
    let (p_ref, _) = plant_orphan_ticket(&fixture, &binding, "race-ref", 70_000);
    set_antigravity_status(&fixture, "idle");
    let p_ref_clone = p_ref.clone();
    let race_ref = RaceOnGet {
        action: std::cell::RefCell::new(Some(move || {
            fs::rename(&p_ref_clone, p_ref_clone.with_extension("refused")).unwrap();
        })),
    };
    let ref_err = message::reconcile(&binding_path, &binding, "race-ref", &race_ref)
        .unwrap_err()
        .to_string();
    assert!(
        ref_err.contains("already settled concurrently"),
        "{ref_err}"
    );

    // 5. Halted session refuses reconciliation while keeping `.pending` untouched.
    let (p_halt, _) = plant_orphan_ticket(&fixture, &binding, "race-halt", 70_000);
    set_antigravity_status(&fixture, "idle");
    let changed = json!({
        "conversationId": "other-conv",
        "cwd": fixture.dir.path().canonicalize().unwrap(),
        "hookEventName": "Stop",
        "fullyIdle": true
    });
    let _ = crewmoor::feedback::ingest(
        fixture.dir.path(),
        &binding.worker.context.instance,
        &crewmoor::config::AgentKind::Antigravity,
        &serde_json::to_vec(&changed).unwrap(),
    );
    let halt_err = message::reconcile(&binding_path, &binding, "race-halt", &Native)
        .unwrap_err()
        .to_string();
    assert!(halt_err.contains("halted"), "{halt_err}");
    assert!(p_halt.exists());
}

#[test]
fn core_reconcile_honors_long_draft_wait_config_and_records_post_unlink_revoked_ms() {
    let fixture = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let binding = fixture.bind();
    let binding_path = write_binding_file(&fixture, &binding, "long-wait-binding.json");
    let (pending_path, _) = plant_orphan_ticket(&fixture, &binding, "long-wait-1", 70_000);
    set_antigravity_status(&fixture, "idle");

    // Configure herdr-core draft_wait = 7200s via XDG_CONFIG_HOME: 70s-old ticket MUST be refused.
    let xdg = fixture.dir.path().join("xdg");
    let hc_dir = xdg.join("herdr-core");
    fs::create_dir_all(&hc_dir).unwrap();
    fs::write(hc_dir.join("config.toml"), "draft_wait = 7200\n").unwrap();
    let refused = run_cli_with_env(
        &[
            "message",
            "reconcile",
            "--json",
            binding_path.to_str().unwrap(),
            "long-wait-1",
        ],
        &[("XDG_CONFIG_HOME", xdg.to_str().unwrap())],
    );
    assert!(!refused.status.success());
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert!(stderr.contains("7205s"), "{stderr}");
    assert!(pending_path.exists());

    // Measure post-RPC timestamp to prove `revoked_ms` is captured AFTER atomic unlink, not before RPCs.
    let post_rpc_ms = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let post_rpc_clone = std::sync::Arc::clone(&post_rpc_ms);
    let slow_get = RaceOnGet {
        action: std::cell::RefCell::new(Some(move || {
            std::thread::sleep(std::time::Duration::from_millis(25));
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            post_rpc_clone.store(now, std::sync::atomic::Ordering::SeqCst);
        })),
    };
    let report = message::reconcile(&binding_path, &binding, "long-wait-1", &slow_get).unwrap();
    let rpc_done = post_rpc_ms.load(std::sync::atomic::Ordering::SeqCst);
    assert!(rpc_done > 0);
    assert!(
        report.revoked_ms >= rpc_done,
        "revoked_ms ({}) must be captured after RPCs/unlink ({rpc_done})",
        report.revoked_ms
    );
    assert!(!pending_path.exists());
}

#[test]
fn core_send_fails_closed_before_submit_on_invalid_or_oversized_herdr_core_config() {
    // 1. Plain Core send fails closed before submitting on oversized (> 4 MiB) config,
    // records `rejected_before_submit` (`core_not_submitted`), and recovers with env override.
    let plain = Fixture::new();
    let plain_binding = plain.bind();
    let plain_binding_path = write_binding_file(&plain, &plain_binding, "plain-cfg-binding.json");
    let plain_msg_path = plain.dir.path().join("plain-cfg-msg.json");
    let plain_msg = Message {
        id: "cfg-fail-plain".into(),
        ..request()
    };
    fs::write(&plain_msg_path, serde_json::to_vec(&plain_msg).unwrap()).unwrap();

    let xdg = plain.dir.path().join("xdg-bad");
    let hc_dir = xdg.join("herdr-core");
    fs::create_dir_all(&hc_dir).unwrap();
    fs::write(hc_dir.join("config.toml"), vec![b'#'; 4 * 1024 * 1024 + 32]).unwrap();

    let denied = run_cli_with_env(
        &[
            "message",
            "send",
            "--compact",
            plain_binding_path.to_str().unwrap(),
            plain_msg_path.to_str().unwrap(),
        ],
        &[("XDG_CONFIG_HOME", xdg.to_str().unwrap())],
    );
    assert!(!denied.status.success());
    let stderr = String::from_utf8(denied.stderr).unwrap();
    assert!(stderr.contains("已拒绝"), "{stderr}");
    assert!(!stderr.contains("结果未确认"), "{stderr}");
    assert!(stderr.contains(message::CORE_SEND_TIMEOUT_ENV), "{stderr}");
    assert!(plain.sends().is_empty());
    let q_plain = message::query(&plain_binding_path, &plain_binding, "cfg-fail-plain").unwrap();
    assert_eq!(q_plain.delivery.status, "rejected_before_submit");
    assert_eq!(
        q_plain.delivery.failure_kind.as_deref(),
        Some("core_not_submitted")
    );

    let recovered = run_cli_with_env(
        &[
            "message",
            "send",
            "--json",
            plain_binding_path.to_str().unwrap(),
            plain_msg_path.to_str().unwrap(),
        ],
        &[
            ("XDG_CONFIG_HOME", xdg.to_str().unwrap()),
            (message::CORE_SEND_TIMEOUT_ENV, "2000"),
        ],
    );
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_eq!(plain.sends().len(), 1);

    // 2. Antigravity Core send fails closed before submit on invalid config, revokes ticket
    // cleanly (zero orphan `.pending` left behind), and records `rejected_before_submit`.
    let agy = Fixture::with_worker(crewmoor::config::AgentKind::Antigravity);
    let agy_binding = agy.bind();
    set_antigravity_status(&agy, "idle");
    let agy_binding_path = write_binding_file(&agy, &agy_binding, "agy-cfg-binding.json");
    let agy_msg_path = agy.dir.path().join("agy-cfg-msg.json");
    let agy_msg = Message {
        id: "cfg-fail-agy".into(),
        ..request()
    };
    fs::write(&agy_msg_path, serde_json::to_vec(&agy_msg).unwrap()).unwrap();

    fs::write(hc_dir.join("config.toml"), "draft_wait = \"broken\"\n").unwrap();
    let agy_denied = run_cli_with_env(
        &[
            "message",
            "send",
            "--compact",
            agy_binding_path.to_str().unwrap(),
            agy_msg_path.to_str().unwrap(),
        ],
        &[("XDG_CONFIG_HOME", xdg.to_str().unwrap())],
    );
    assert!(!agy_denied.status.success());
    let agy_stderr = String::from_utf8(agy_denied.stderr).unwrap();
    assert!(agy_stderr.contains("已拒绝"), "{agy_stderr}");
    assert!(!agy_stderr.contains("结果未确认"), "{agy_stderr}");
    assert!(agy_stderr.contains("task not released"), "{agy_stderr}");
    assert!(
        agy_stderr.contains(message::CORE_SEND_TIMEOUT_ENV),
        "{agy_stderr}"
    );
    assert!(agy.sends().is_empty());
    assert!(pending_ticket_files(agy.dir.path()).is_empty());
    let q_agy = message::query(&agy_binding_path, &agy_binding, "cfg-fail-agy").unwrap();
    assert_eq!(q_agy.delivery.status, "rejected_before_submit");
    assert_eq!(
        q_agy.delivery.failure_kind.as_deref(),
        Some("core_not_submitted")
    );

    // Explicit CREWMOOR_CORE_SEND_TIMEOUT_MS bypasses bad config and reaches core terminal.send.
    agy.state.lock().unwrap()["mode"] = json!("blocked");
    let agy_override = run_cli_with_env(
        &[
            "message",
            "send",
            "--compact",
            agy_binding_path.to_str().unwrap(),
            agy_msg_path.to_str().unwrap(),
        ],
        &[
            ("XDG_CONFIG_HOME", xdg.to_str().unwrap()),
            (message::CORE_SEND_TIMEOUT_ENV, "2000"),
        ],
    );
    assert!(!agy_override.status.success());
    let override_err = String::from_utf8(agy_override.stderr).unwrap();
    assert!(
        override_err.contains("native dialog needs attention"),
        "{override_err}"
    );
    assert_eq!(agy.sends().len(), 1);
    assert!(pending_ticket_files(agy.dir.path()).is_empty());
}
