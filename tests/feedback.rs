#[path = "support/hook.rs"]
mod hook;
use crewmoor::{
    config::AgentKind,
    feedback::{self, Evidence, Registration},
};
use serde_json::{Value, json};
use std::process::Command;

fn registration(dir: &std::path::Path) -> Registration {
    Registration {
        team: "feedback-test".into(),
        role: "developer".into(),
        task: "issue-4".into(),
        cwd: dir.to_path_buf(),
        agent: AgentKind::Claude,
        agent_version: Some("2.1.316 (Claude Code)".into()),
        evidence: Evidence::Synthetic,
        native_session_id: None,
    }
}
fn payload(dir: &std::path::Path, event: &str) -> Value {
    json!({"session_id":"claude-native-1","cwd":dir,"hook_event_name":event,
        "source":"startup","prompt":"SECRET_PROMPT","last_assistant_message":"SECRET_REPLY",
        "transcript_path":"/private/never-read","tool_input":{"key":"SECRET_TOOL"}})
}
#[test]
fn claude_native_events_and_explicit_business_reports_have_separate_meanings() {
    let dir = tempfile::tempdir().unwrap();
    let context = feedback::register(dir.path(), registration(dir.path())).unwrap();
    for name in [
        "SessionStart",
        "UserPromptSubmit",
        "Stop",
        "StopFailure",
        "SessionEnd",
    ] {
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&payload(dir.path(), name)).unwrap(),
        )
        .unwrap();
    }
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert_eq!(view["agent_state"], "unknown");
    assert!(view["latest_business_report"].is_null());
    let encoded = view.to_string();
    for private in [
        "SECRET_",
        "transcript_path",
        "last_assistant_message",
        "tool_input",
    ] {
        assert!(!encoded.contains(private));
    }
    feedback::report(
        dir.path(),
        &context.instance,
        "claude-native-1",
        "skill",
        "progress",
        "Review complete; tests still running",
    )
    .unwrap();
    feedback::report(
        dir.path(),
        &context.instance,
        "claude-native-1",
        "agent",
        "complete",
        "Implemented requested change and validated it",
    )
    .unwrap();
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert_eq!(view["latest_business_report"]["source"], "agent-report");
    assert_eq!(view["latest_business_report"]["event"], "complete");
    assert_eq!(view["context"]["registration"]["evidence"], "synthetic");
}
#[test]
fn hook_callback_is_a_real_rust_subprocess_but_fixture_evidence_stays_synthetic() {
    let dir = tempfile::tempdir().unwrap();
    let context = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let input = serde_json::to_vec(&payload(dir.path(), "SessionStart")).unwrap();
    let output = hook::run(
        "claude",
        dir.path(),
        &[(feedback::INSTANCE_ENV, &context.instance)],
        Some(&input),
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"{}\n");
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert_eq!(view["events"].as_array().unwrap().len(), 1);
}

#[test]
fn antigravity_hooks_use_the_native_conversation_and_keep_stop_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let mut entry = registration(dir.path());
    entry.agent = AgentKind::Antigravity;
    entry.agent_version = Some("1.5.22".into());
    let context = feedback::register(dir.path(), entry).unwrap();
    let instance = &context.instance;
    let registry = dir.path();
    for name in ["SessionStart", "Stop"] {
        let input = json!({"conversationId":"agy-native-1", "cwd":registry, "hookEventName":name,
            "fullyIdle":false, "continuationActive":true, "lastUserInput":"SECRET_PROMPT"});
        feedback::ingest(
            registry,
            instance,
            &AgentKind::Antigravity,
            &serde_json::to_vec(&input).unwrap(),
        )
        .unwrap();
    }
    let show = feedback::show(registry, instance).unwrap();
    assert_eq!(
        show["latest_native_event"]["native_session_id"],
        "agy-native-1"
    );
    assert_eq!(
        show["latest_native_event"]["native"],
        json!({"fully_idle":false,"continuation_active":true})
    );
    assert_eq!(show["agent_state"], "unknown");
    assert!(show["latest_business_report"].is_null());
    assert!(!show.to_string().contains("SECRET_PROMPT"));
}

#[test]
fn antigravity_hooks_refuse_to_replace_the_registered_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let mut entry = registration(dir.path());
    entry.agent = AgentKind::Antigravity;
    entry.native_session_id = Some("original-session".into());
    let context = feedback::register(dir.path(), entry).unwrap();
    let input = json!({"conversationId":"switched-session", "cwd":dir.path(), "hookEventName":"SessionStart"});
    let result = feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Antigravity,
        &serde_json::to_vec(&input).unwrap(),
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("native session differs")
    );
    let show = feedback::show(dir.path(), &context.instance).unwrap();
    assert_eq!(
        show["latest_session_rejection"]["native"]["associated_session"],
        "original-session"
    );
    assert!(show["latest_native_event"].is_null());
}

#[test]
fn unassociated_antigravity_stop_hook_preserves_the_native_stop() {
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args([
            "feedback",
            "hook",
            "antigravity",
            "/unused/registry",
            "--stop",
        ])
        .env_remove(feedback::INSTANCE_ENV)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"{\"decision\":\"stop\"}\n");
}
#[test]
fn unassociated_global_hook_does_not_wait_for_input_or_create_records() {
    let dir = tempfile::tempdir().unwrap();
    // A global hook without context must not read stdin.
    let output = hook::run("claude", dir.path(), &[], None);
    assert!(output.status.success());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
#[test]
fn mismatched_session_kind_cwd_and_unassociated_business_reports_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let context = feedback::register(dir.path(), registration(dir.path())).unwrap();
    assert!(
        feedback::report(
            dir.path(),
            &context.instance,
            "unbound",
            "agent",
            "complete",
            "not proven"
        )
        .is_err()
    );
    let input = payload(dir.path(), "SessionStart");
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Codex,
            &serde_json::to_vec(&input).unwrap()
        )
        .is_err()
    );
    feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&input).unwrap(),
    )
    .unwrap();
    let mut other = payload(dir.path(), "Stop");
    other["session_id"] = json!("different");
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&other).unwrap()
        )
        .is_err()
    );
    assert!(
        feedback::report(
            dir.path(),
            &context.instance,
            "different",
            "agent",
            "complete",
            "wrong session"
        )
        .is_err()
    );
    other["cwd"] = json!("/");
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&other).unwrap()
        )
        .is_err()
    );
    assert!(
        feedback::report(
            dir.path(),
            &context.instance,
            "claude-native-1",
            "container",
            "complete",
            "wrong source"
        )
        .is_err()
    );
}

#[test]
fn codex_has_its_own_event_set_and_repeated_sessionstart_is_not_ready_or_a_new_instance() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = registration(dir.path());
    config.agent = AgentKind::Codex;
    config.agent_version = Some("codex-cli 0.166.0".into());
    let context = feedback::register(dir.path(), config).unwrap();
    for source in ["startup", "resume", "compact"] {
        let mut input = payload(dir.path(), "SessionStart");
        input["source"] = json!(source);
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Codex,
            &serde_json::to_vec(&input).unwrap(),
        )
        .unwrap();
    }
    for name in ["Stop", "Interrupt", "PermissionRequest"] {
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Codex,
            &serde_json::to_vec(&payload(dir.path(), name)).unwrap(),
        )
        .unwrap();
    }
    for unsupported in [
        "StopFailure",
        "Notification",
        "TaskCompleted",
        "SubagentStart",
        "SubagentStop",
    ] {
        assert!(
            feedback::ingest(
                dir.path(),
                &context.instance,
                &AgentKind::Codex,
                &serde_json::to_vec(&payload(dir.path(), unsupported)).unwrap()
            )
            .is_err()
        );
    }
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert_eq!(view["context"]["instance"], context.instance);
    let events = view["events"].as_array().unwrap();
    assert_eq!(events.len(), 11);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["source"] == "native-hook")
            .count(),
        6
    );
    assert_eq!(view["agent_state"], "unknown");
    assert!(view["latest_business_report"].is_null());
}
#[test]
fn unknown_marker_does_not_read_stdin_and_known_context_failure_never_blocks_agent() {
    let dir = tempfile::tempdir().unwrap();
    let unknown = [(feedback::INSTANCE_ENV, "not-registered")];
    assert!(
        hook::run("claude", dir.path(), &unknown, None)
            .status
            .success()
    );
    let context = feedback::register(dir.path(), registration(dir.path())).unwrap();
    // A Codex callback on a Claude context is refused before stdin is read.
    let known = [(feedback::INSTANCE_ENV, context.instance.as_str())];
    let mismatched = hook::run("codex", dir.path(), &known, None);
    assert!(mismatched.status.success());
    assert!(String::from_utf8_lossy(&mismatched.stderr).contains("not recorded"));
    assert!(
        feedback::show(dir.path(), &context.instance).unwrap()["events"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let output = hook::run("claude", dir.path(), &known, Some(b""));
    assert!(output.status.success());
    assert_eq!(output.stdout, b"{}\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("not recorded"));
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    let events = view["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["native"]["reason"], "invalid-input");
    assert!(view["latest_native_event"].is_null());
}

#[test]
fn public_cli_register_report_show_keeps_business_source_and_reports_errors() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("registration.json");
    let mut registration = registration(dir.path());
    registration.native_session_id = Some("known-native-session".into());
    std::fs::write(&config, serde_json::to_vec(&registration).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["feedback", "register"])
        .arg(dir.path())
        .arg(&config)
        .output()
        .unwrap();
    assert!(output.status.success());
    let context: Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = context["instance"].as_str().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["feedback", "report"])
        .arg(dir.path())
        .args([
            id,
            "known-native-session",
            "skill",
            "ready",
            "I loaded the task conventions",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["feedback", "show"])
        .arg(dir.path())
        .arg(id)
        .output()
        .unwrap();
    assert!(output.status.success());
    let view: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(view["latest_native_event"].is_null());
    assert_eq!(view["latest_business_report"]["event"], "ready");
    for args in [
        vec!["feedback"],
        vec!["feedback", "nonsense"],
        vec!["feedback", "hooks"],
        vec!["feedback", "hooks", "nonsense"],
    ] {
        assert!(
            !Command::new(env!("CARGO_BIN_EXE_crewmoor"))
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}
#[test]
fn main_binding_requires_expected_session_and_subagent_facts_never_create_an_instance() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = registration(dir.path());
    config.native_session_id = Some("expected".into());
    let context = feedback::register(dir.path(), config).unwrap();
    let mut input = payload(dir.path(), "SessionStart");
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&input).unwrap()
        )
        .is_err()
    );
    input["session_id"] = json!("expected");
    input["agent_id"] = json!("subagent-1");
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&input).unwrap()
        )
        .is_err()
    );
    input.as_object_mut().unwrap().remove("agent_id");
    feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&input).unwrap(),
    )
    .unwrap();
    input["hook_event_name"] = json!("SubagentStop");
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&input).unwrap()
        )
        .is_err()
    );
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    let events = view["events"].as_array().unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["source"], feedback::REJECTED);
    assert_eq!(events[0]["native"]["associated_session"], "expected");
    assert_eq!(events[1]["native"]["reason"], "subagent-enrollment");
    assert_eq!(events[2]["source"], "native-hook");
    assert_eq!(events[3]["native"]["reason"], "uncollected-event");
    assert_eq!(view["latest_business_report"], Value::Null);
}

#[test]
fn free_form_tool_failure_error_never_reaches_disk_or_show() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = registration(dir.path());
    config.native_session_id = Some("claude-native-1".into());
    let context = feedback::register(dir.path(), config).unwrap();
    for error in [
        Some("command failed: fake_secret=PRIVATE_TOOL_OUTPUT".to_owned()),
        Some("PRIVATE_TOOL_OUTPUT\n".repeat(512)),
        None,
    ] {
        let mut input = payload(dir.path(), "PostToolUseFailure");
        input["error"] = json!(error);
        input["error_details"] = json!("PRIVATE_DETAILS");
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&input).unwrap(),
        )
        .unwrap();
        let view = feedback::show(dir.path(), &context.instance).unwrap();
        let event = view["events"].as_array().unwrap().last().unwrap();
        assert_eq!(event["native"]["error_present"], error.is_some());
        assert!(event["native"].get("error").is_none());
        let disk = std::fs::read_to_string(
            dir.path()
                .join("instances")
                .join(&context.instance)
                .join("events.jsonl"),
        )
        .unwrap();
        assert!(!disk.contains("PRIVATE_"));
        assert!(!view.to_string().contains("PRIVATE_"));
    }
}
#[test]
fn stop_failure_error_accepts_only_documented_kinds_and_other_events_ignore_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = registration(dir.path());
    config.native_session_id = Some("claude-native-1".into());
    let context = feedback::register(dir.path(), config).unwrap();
    for (kind, expected) in [
        (Some("rate_limit"), "rate_limit"),
        (Some("cloud_credential_error"), "cloud_credential_error"),
        (Some("PRIVATE_API_ERROR=fake_secret"), "unknown"),
        (None, "unknown"),
    ] {
        let mut input = payload(dir.path(), "StopFailure");
        input["error"] = json!(kind);
        input["error_details"] = json!("PRIVATE_DETAILS");
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&input).unwrap(),
        )
        .unwrap();
        let view = feedback::show(dir.path(), &context.instance).unwrap();
        assert_eq!(view["latest_native_event"]["native"]["error"], expected);
        assert!(view["latest_business_report"].is_null());
    }
    let mut input = payload(dir.path(), "Stop");
    input["error"] = json!("PRIVATE_UNEXPECTED_FIELD");
    feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&input).unwrap(),
    )
    .unwrap();
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert!(view["latest_native_event"]["native"].get("error").is_none());
    let disk = std::fs::read_to_string(
        dir.path()
            .join("instances")
            .join(&context.instance)
            .join("events.jsonl"),
    )
    .unwrap();
    assert!(!disk.contains("PRIVATE_"));
    assert!(!view.to_string().contains("PRIVATE_"));
}

#[test]
fn antigravity_subagent_hooks_never_enroll_or_halt_bound_root_session() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let mut config = registration(dir.path());
    config.agent = AgentKind::Antigravity;
    let context = feedback::register(dir.path(), config).unwrap();
    // Subagent SessionStart before root enrollment is refused as subagent-enrollment.
    let pre_sub_start = json!({
        "conversationId": "agy-sub-0",
        "parentConversationId": "agy-root-1",
        "rootConversationId": "agy-root-1",
        "cwd": cwd,
        "hookEventName": "SessionStart"
    });
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Antigravity,
            &serde_json::to_vec(&pre_sub_start).unwrap()
        )
        .is_err()
    );
    // Root SessionStart enrolls normally (rootConversationId == conversationId is root, not subagent).
    let root_start = json!({
        "conversationId": "agy-root-1",
        "rootConversationId": "agy-root-1",
        "cwd": cwd,
        "hookEventName": "SessionStart"
    });
    feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Antigravity,
        &serde_json::to_vec(&root_start).unwrap(),
    )
    .unwrap();
    // Subagent SessionStart and Stop after root enrollment are refused without session-rejected halt.
    let sub_start = json!({
        "conversationId": "agy-sub-1",
        "parentConversationId": "agy-root-1",
        "cwd": cwd,
        "hookEventName": "SessionStart"
    });
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Antigravity,
            &serde_json::to_vec(&sub_start).unwrap()
        )
        .is_err()
    );
    let sub_stop = json!({
        "conversationId": "agy-sub-2",
        "rootConversationId": "agy-root-1",
        "cwd": cwd,
        "hookEventName": "Stop",
        "fullyIdle": true
    });
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Antigravity,
            &serde_json::to_vec(&sub_stop).unwrap()
        )
        .is_err()
    );
    feedback::require_unchanged(dir.path(), &context).unwrap();
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert!(view["latest_session_rejection"].is_null());
    assert_eq!(
        view["latest_hook_rejection"]["native"]["reason"],
        "subagent-event"
    );
    // Genuine root conversation change still records session-rejected and halts.
    let changed_root = json!({
        "conversationId": "agy-root-2",
        "cwd": cwd,
        "hookEventName": "SessionStart"
    });
    assert!(
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Antigravity,
            &serde_json::to_vec(&changed_root).unwrap()
        )
        .is_err()
    );
    assert!(feedback::require_unchanged(dir.path(), &context).is_err());
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert_eq!(
        view["latest_session_rejection"]["source"],
        feedback::REJECTED
    );
    assert!(feedback::cli(&["report-to".into()]).is_err());
}

#[test]
fn registration_agent_version_is_optional_omitted_when_none_and_keeps_legacy_and_safety_checks() {
    let dir = tempfile::tempdir().unwrap();
    let omitted: Registration = serde_json::from_value(json!({
        "team": "feedback-opt",
        "role": "dev",
        "task": "issue-124",
        "cwd": dir.path(),
        "agent": "codex",
        "evidence": "synthetic",
        "native_session_id": null
    }))
    .unwrap();
    assert_eq!(omitted.agent_version, None);
    let context = feedback::register(dir.path(), omitted).unwrap();
    let saved_path = dir
        .path()
        .join("instances")
        .join(&context.instance)
        .join("context.json");
    let raw: Value = serde_json::from_slice(&std::fs::read(&saved_path).unwrap()).unwrap();
    assert!(raw["registration"].get("agent_version").is_none());
    let loaded: feedback::Context =
        serde_json::from_slice(&std::fs::read(&saved_path).unwrap()).unwrap();
    assert_eq!(loaded.registration.agent_version, None);
    let shown = feedback::show(dir.path(), &context.instance).unwrap();
    assert!(
        shown["context"]["registration"]
            .get("agent_version")
            .is_none()
    );

    // Historical registration with agent_version stays readable and preserves its value.
    let legacy: Registration = serde_json::from_value(json!({
        "team": "feedback-opt",
        "role": "dev",
        "task": "issue-124",
        "cwd": dir.path(),
        "agent": "claude",
        "agent_version": "2.1.316 (Claude Code)",
        "evidence": "synthetic",
        "native_session_id": null
    }))
    .unwrap();
    let legacy_ctx = feedback::register(dir.path(), legacy).unwrap();
    assert_eq!(
        legacy_ctx.registration.agent_version.as_deref(),
        Some("2.1.316 (Claude Code)")
    );

    // Non-empty invalid diagnostic text is still rejected.
    let mut bad = registration(dir.path());
    bad.agent_version = Some("bad\nversion".into());
    assert!(feedback::register(dir.path(), bad).is_err());
}

const ISSUE61_PARTIAL_PREFIX: &[u8] = br#"{"received_ms":1793976171960,"source":"native-hook","event":"UserPromptSubmit","native_session_id":"01a1ae81-dde1-7ca1-8322-adf726df2b80","native":{"turn_id":""#;
const ISSUE61_COMPLETE_STOP: &[u8] = br#"{"received_ms":1793976363677,"source":"native-hook","event":"Stop","native_session_id":"01a1ae81-dde1-7ca1-8322-adf726df2b80","native":{"stop_hook_active":false,"turn_id":"01a1b14e-d011-7673-8354-249775fed91d"},"summary":null}"#;

fn instance_root(registry: &std::path::Path, instance: &str) -> std::path::PathBuf {
    registry.join("instances").join(instance)
}

#[test]
fn short_write_enospc_rolls_back_partial_bytes_and_surfaces_error() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let context = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let start = payload(dir.path(), "SessionStart");
    feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let journal = instance_root(dir.path(), &context.instance).join("events.jsonl");
    let before = std::fs::read(&journal).unwrap();

    let stop_event = feedback::Event {
        received_ms: 1_793_976_171_960,
        source: "native-hook".into(),
        event: "UserPromptSubmit".into(),
        native_session_id: "claude-native-1".into(),
        native: json!({"turn_id": "turn-1"}),
        summary: None,
    };
    let err = feedback::record_with_writer(
        dir.path(),
        &context,
        &stop_event,
        false,
        &mut |file, bytes| {
            file.write_all(&bytes[..40])?;
            Err(std::io::Error::from_raw_os_error(libc::ENOSPC))
        },
    )
    .err()
    .expect("short write must fail")
    .to_string();
    assert!(err.contains("feedback journal append failed"), "{err}");
    assert_eq!(std::fs::read(&journal).unwrap(), before);

    // Subsequent normal Hook append succeeds cleanly on line 2.
    let stop = payload(dir.path(), "Stop");
    feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&stop).unwrap(),
    )
    .unwrap();
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert_eq!(view["events"].as_array().unwrap().len(), 2);
}

#[test]
fn preexisting_unterminated_partial_tail_is_quarantined_before_next_append() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let context = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let start = payload(dir.path(), "SessionStart");
    feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let root = instance_root(dir.path(), &context.instance);
    let journal = root.join("events.jsonl");
    let ctx_before = std::fs::read(root.join("context.json")).unwrap();
    let sess_before = std::fs::read(root.join("native-session.json")).unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .unwrap()
        .write_all(ISSUE61_PARTIAL_PREFIX)
        .unwrap();

    // Locked `show` surfaces exact file path, line 2, and repair command instead of silently skipping.
    let show_err = feedback::show(dir.path(), &context.instance)
        .unwrap_err()
        .to_string();
    assert!(
        show_err.contains(&journal.display().to_string()),
        "{show_err}"
    );
    assert!(show_err.contains("at line 2"), "{show_err}");
    assert!(show_err.contains("crewmoor feedback repair"), "{show_err}");

    // Next normal Hook append quarantines the 159-byte half-line and writes on a clean new line.
    let stop = payload(dir.path(), "Stop");
    feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&stop).unwrap(),
    )
    .unwrap();
    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert_eq!(view["events"].as_array().unwrap().len(), 2);
    assert_eq!(view["latest_native_event"]["event"], "Stop");
    let qfiles: Vec<_> = std::fs::read_dir(root.join("quarantine"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(qfiles.len(), 1);
    assert_eq!(std::fs::read(&qfiles[0]).unwrap(), ISSUE61_PARTIAL_PREFIX);
    assert_eq!(
        std::fs::read(root.join("context.json")).unwrap(),
        ctx_before
    );
    assert_eq!(
        std::fs::read(root.join("native-session.json")).unwrap(),
        sess_before
    );
}

#[test]
fn spliced_issue61_bad_line_diagnoses_with_path_and_line_and_repairs_with_quarantine() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let context = feedback::register(dir.path(), registration(dir.path())).unwrap();
    for ev in ["SessionStart", "UserPromptSubmit"] {
        let input = payload(dir.path(), ev);
        feedback::ingest(
            dir.path(),
            &context.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&input).unwrap(),
        )
        .unwrap();
    }
    let root = instance_root(dir.path(), &context.instance);
    let journal = root.join("events.jsonl");
    let clean_prefix = std::fs::read(&journal).unwrap();
    let ctx_before = std::fs::read(root.join("context.json")).unwrap();
    let sess_before = std::fs::read(root.join("native-session.json")).unwrap();

    // Line 3: exact 159-byte partial prefix + 226-byte complete Stop + '\n' (386 bytes total);
    // line 4: garbage; line 5: unterminated tail.
    let mut spliced = Vec::new();
    spliced.extend_from_slice(ISSUE61_PARTIAL_PREFIX);
    spliced.extend_from_slice(ISSUE61_COMPLETE_STOP);
    assert_eq!(ISSUE61_PARTIAL_PREFIX.len(), 159);
    assert_eq!(ISSUE61_COMPLETE_STOP.len(), 226);
    assert_eq!(spliced.len() + 1, 386);
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap();
        f.write_all(&spliced).unwrap();
        f.write_all(b"\ncorrupt-garbage-line\n{\"received_ms\":9")
            .unwrap();
    }
    let original_bytes = std::fs::read(&journal).unwrap();

    // Both `show` and `require_unchanged` fail closed with file path, line 3, and repair guidance.
    for err in [
        feedback::show(dir.path(), &context.instance)
            .unwrap_err()
            .to_string(),
        feedback::require_unchanged(dir.path(), &context)
            .unwrap_err()
            .to_string(),
    ] {
        assert!(err.contains(&journal.display().to_string()), "{err}");
        assert!(err.contains("at line 3"), "{err}");
        assert!(err.contains("session state unknown"), "{err}");
        assert!(err.contains("crewmoor feedback repair"), "{err}");
    }

    // Explicit CLI repair quarantines bad bytes, recovers verbatim Stop, keeps intact lines verbatim.
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["feedback", "repair"])
        .arg(dir.path())
        .arg(&context.instance)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["repaired"], true);
    assert_eq!(report["unchanged_records"], 2);
    assert_eq!(report["recovered_records"], 1);
    assert_eq!(report["original_bytes"], original_bytes.len());
    let backup = std::path::Path::new(report["original_backup"].as_str().unwrap());
    assert_eq!(std::fs::read(backup).unwrap(), original_bytes);
    let frags = report["quarantined_fragments"].as_array().unwrap();
    assert_eq!(frags.len(), 3);
    assert_eq!(frags[0]["line"], 3);
    assert_eq!(frags[0]["kind"], "spliced-prefix");
    assert_eq!(frags[0]["raw_bytes"], 159);
    assert_eq!(frags[0]["recovered_bytes"], 226);
    assert_eq!(frags[0]["recovered_event"], "Stop");
    assert_eq!(
        std::fs::read(frags[0]["raw_file"].as_str().unwrap()).unwrap(),
        ISSUE61_PARTIAL_PREFIX
    );
    assert_eq!(frags[1]["line"], 4);
    assert_eq!(frags[1]["kind"], "corrupt-line");
    assert_eq!(
        std::fs::read(frags[1]["raw_file"].as_str().unwrap()).unwrap(),
        b"corrupt-garbage-line"
    );
    assert_eq!(frags[2]["line"], 5);
    assert_eq!(frags[2]["kind"], "unterminated-tail");
    assert_eq!(
        std::fs::read(frags[2]["raw_file"].as_str().unwrap()).unwrap(),
        br#"{"received_ms":9"#
    );

    let mut expected_repaired = clean_prefix;
    expected_repaired.extend_from_slice(ISSUE61_COMPLETE_STOP);
    expected_repaired.push(b'\n');
    assert_eq!(std::fs::read(&journal).unwrap(), expected_repaired);
    assert_eq!(
        std::fs::read(root.join("context.json")).unwrap(),
        ctx_before
    );
    assert_eq!(
        std::fs::read(root.join("native-session.json")).unwrap(),
        sess_before
    );

    let view = feedback::show(dir.path(), &context.instance).unwrap();
    assert_eq!(view["events"].as_array().unwrap().len(), 3);
    assert_eq!(view["latest_native_event"]["event"], "Stop");
    assert!(view["latest_session_rejection"].is_null());

    // Second repair on clean journal is a zero-write no-op; missing journal also succeeds cleanly.
    let second = feedback::repair(dir.path(), &context.instance).unwrap();
    assert_eq!(second["repaired"], false);
    assert_eq!(second["unchanged_records"], 3);
    assert!(second["quarantine_dir"].is_null());

    let fresh = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let empty = feedback::repair(dir.path(), &fresh.instance).unwrap();
    assert_eq!(empty["repaired"], false);
    assert_eq!(empty["unchanged_records"], 0);
    assert!(feedback::cli(&["repair".into()]).is_err());
}

#[test]
fn spliced_session_rejected_and_non_utf8_preserve_halt_and_diagnostics() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let context = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let start = payload(dir.path(), "SessionStart");
    feedback::ingest(
        dir.path(),
        &context.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let root = instance_root(dir.path(), &context.instance);
    let journal = root.join("events.jsonl");

    let rejection_json = serde_json::to_vec(&feedback::Event {
        received_ms: 1_793_976_500_000,
        source: feedback::REJECTED.into(),
        event: "SessionStart".into(),
        native_session_id: "claude-other-2".into(),
        native: json!({"source":"clear","from":"native-hook","associated_session":"claude-native-1"}),
        summary: None,
    })
    .unwrap();
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap();
        f.write_all(ISSUE61_PARTIAL_PREFIX).unwrap();
        f.write_all(&rejection_json).unwrap();
        f.write_all(b"\n\xff\xfe\n").unwrap();
    }
    let err = feedback::require_unchanged(dir.path(), &context)
        .unwrap_err()
        .to_string();
    assert!(err.contains("at line 2"), "{err}");
    assert!(err.contains("session state unknown"), "{err}");

    let report = feedback::repair(dir.path(), &context.instance).unwrap();
    assert_eq!(report["repaired"], true);
    assert_eq!(report["recovered_records"], 1);
    assert_eq!(report["quarantined_fragments"][1]["line"], 3);
    assert_eq!(
        std::fs::read(
            report["quarantined_fragments"][1]["raw_file"]
                .as_str()
                .unwrap()
        )
        .unwrap(),
        b"\xff\xfe"
    );

    // Recovered session-rejected MUST remain enforced after repair.
    let halt = feedback::require_unchanged(dir.path(), &context)
        .unwrap_err()
        .to_string();
    assert!(halt.contains("team halted"), "{halt}");

    // Even if ENOSPC fails appending a native-hook rejection, session-rejected.flag still halts.
    let ctx2 = feedback::register(dir.path(), registration(dir.path())).unwrap();
    feedback::ingest(
        dir.path(),
        &ctx2.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let foreign = feedback::Event {
        received_ms: 1_793_976_600_000,
        source: "native-hook".into(),
        event: "SessionStart".into(),
        native_session_id: "claude-foreign-3".into(),
        native: json!({"source":"clear"}),
        summary: None,
    };
    assert!(
        feedback::record_with_writer(dir.path(), &ctx2, &foreign, true, &mut |_, _| {
            Err(std::io::Error::from_raw_os_error(libc::ENOSPC))
        })
        .is_err()
    );
    let flag_halt = feedback::require_unchanged(dir.path(), &ctx2)
        .unwrap_err()
        .to_string();
    assert!(flag_halt.contains("team halted"), "{flag_halt}");
}

fn dir_entries(path: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn corrupt_session_rejected_variants_block_require_unchanged_and_align_with_repair() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let bad_from = br#"{"received_ms":1,"source":"session-rejected","event":"SessionStart","native_session_id":"x","native":{"from":42},"summary":null}"#;
    for raw_bad in [
        br#"{"source":"session-rejected"}"#.as_slice(),
        bad_from.as_slice(),
    ] {
        assert_corrupt_rejection_blocked_without_flag(dir.path(), raw_bad);
    }

    // With session-rejected.flag already present, repair safely quarantines the corrupt record
    // while the flag keeps halt enforced.
    let ctx = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let root = instance_root(dir.path(), &ctx.instance);
    let journal = root.join("events.jsonl");
    let start = payload(dir.path(), "SessionStart");
    feedback::ingest(
        dir.path(),
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    std::fs::write(root.join("session-rejected.flag"), b"1").unwrap();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .unwrap();
    f.write_all(bad_from).unwrap();
    f.write_all(b"\n").unwrap();
    drop(f);
    assert!(feedback::show(dir.path(), &ctx.instance).is_err());
    let report = feedback::repair(dir.path(), &ctx.instance).unwrap();
    assert_eq!(report["repaired"], true);
    assert_eq!(report["quarantined_fragments"][0]["kind"], "corrupt-line");
    assert!(
        feedback::require_unchanged(dir.path(), &ctx)
            .unwrap_err()
            .to_string()
            .contains("team halted")
    );

    // Valid explicit report rejection does not trigger halt and is considered clean by repair.
    let ctx_rep = feedback::register(dir.path(), registration(dir.path())).unwrap();
    feedback::ingest(
        dir.path(),
        &ctx_rep.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    assert!(
        feedback::report(
            dir.path(),
            &ctx_rep.instance,
            "other-session",
            "agent",
            "progress",
            "wrong session"
        )
        .is_err()
    );
    feedback::require_unchanged(dir.path(), &ctx_rep).unwrap();
    assert_eq!(
        feedback::repair(dir.path(), &ctx_rep.instance).unwrap()["repaired"],
        false
    );
}

fn assert_corrupt_rejection_blocked_without_flag(registry: &std::path::Path, raw_bad: &[u8]) {
    use std::io::Write;
    let ctx = feedback::register(registry, registration(registry)).unwrap();
    let root = instance_root(registry, &ctx.instance);
    let journal = root.join("events.jsonl");
    let start = payload(registry, "SessionStart");
    feedback::ingest(
        registry,
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .unwrap();
    f.write_all(raw_bad).unwrap();
    f.write_all(b"\n").unwrap();
    drop(f);
    let before = std::fs::read(&journal).unwrap();
    assert!(feedback::show(registry, &ctx.instance).is_err());
    let check_err = feedback::require_unchanged(registry, &ctx)
        .unwrap_err()
        .to_string();
    assert!(check_err.contains("at line 2"), "{check_err}");
    assert!(check_err.contains("session state unknown"), "{check_err}");

    let repair_err = feedback::repair(registry, &ctx.instance)
        .unwrap_err()
        .to_string();
    assert!(
        repair_err.contains("refusing to commit repair"),
        "{repair_err}"
    );
    assert!(repair_err.contains("line 2"), "{repair_err}");
    // Original journal stays untouched and forensic report records repaired=false.
    assert_eq!(std::fs::read(&journal).unwrap(), before);
    let qdir = std::fs::read_dir(root.join("quarantine"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let report: Value =
        serde_json::from_slice(&std::fs::read(qdir.join("report.json")).unwrap()).unwrap();
    assert_eq!(report["repaired"], false);
    assert_eq!(report["blocked_reason"], "unrecoverable-session-rejection");
}

#[test]
fn reverse_spliced_complete_rejection_and_stop_without_flag_preserves_both_and_keeps_halt() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let ctx = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let start = payload(dir.path(), "SessionStart");
    feedback::ingest(
        dir.path(),
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let root = instance_root(dir.path(), &ctx.instance);
    let journal = root.join("events.jsonl");
    assert!(!root.join("session-rejected.flag").exists());
    let clean_prefix = std::fs::read(&journal).unwrap();
    let rejection_json = serde_json::to_vec(&feedback::Event {
        received_ms: 1_793_976_500_000,
        source: feedback::REJECTED.into(),
        event: "SessionStart".into(),
        native_session_id: "claude-other-2".into(),
        native: json!({"source":"clear","from":"native-hook","associated_session":"claude-native-1"}),
        summary: None,
    })
    .unwrap();
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap();
        f.write_all(&rejection_json).unwrap();
        f.write_all(ISSUE61_COMPLETE_STOP).unwrap();
        f.write_all(b"\n").unwrap();
    }

    let check_err = feedback::require_unchanged(dir.path(), &ctx)
        .unwrap_err()
        .to_string();
    assert!(check_err.contains("at line 2"), "{check_err}");

    let report = feedback::repair(dir.path(), &ctx.instance).unwrap();
    assert_eq!(report["repaired"], true);
    assert_eq!(report["unchanged_records"], 1);
    assert_eq!(report["recovered_records"], 2);
    assert_eq!(
        report["quarantined_fragments"][0]["kind"],
        "spliced-boundary"
    );
    assert_eq!(
        report["quarantined_fragments"][0]["recovered_events"],
        json!(["SessionStart", "Stop"])
    );

    let mut expected = clean_prefix;
    expected.extend_from_slice(&rejection_json);
    expected.push(b'\n');
    expected.extend_from_slice(ISSUE61_COMPLETE_STOP);
    expected.push(b'\n');
    assert_eq!(std::fs::read(&journal).unwrap(), expected);

    // Halt MUST still be enforced after repair even with zero session-rejected.flag.
    let halt = feedback::require_unchanged(dir.path(), &ctx)
        .unwrap_err()
        .to_string();
    assert!(halt.contains("team halted"), "{halt}");
    let view = feedback::show(dir.path(), &ctx.instance).unwrap();
    assert_eq!(view["events"].as_array().unwrap().len(), 3);
    assert!(!view["latest_session_rejection"].is_null());
}

#[test]
fn repair_on_clean_or_missing_journal_makes_zero_writes_and_rejects_fifo() {
    let dir = tempfile::tempdir().unwrap();
    // 1. Missing journal: only context.json exists; repair must not create operation.lock or quarantine.
    let fresh = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let fresh_root = instance_root(dir.path(), &fresh.instance);
    let before = dir_entries(&fresh_root);
    assert_eq!(before, vec!["context.json"]);
    let report = feedback::repair(dir.path(), &fresh.instance).unwrap();
    assert_eq!(report["repaired"], false);
    assert_eq!(dir_entries(&fresh_root), before);

    // 2. Clean journal without operation.lock: repair must leave directory entries unchanged.
    let clean = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let clean_root = instance_root(dir.path(), &clean.instance);
    let start = payload(dir.path(), "SessionStart");
    feedback::ingest(
        dir.path(),
        &clean.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    std::fs::remove_file(clean_root.join("operation.lock")).unwrap();
    let clean_before = dir_entries(&clean_root);
    let journal_before = std::fs::read(clean_root.join("events.jsonl")).unwrap();
    let clean_report = feedback::repair(dir.path(), &clean.instance).unwrap();
    assert_eq!(clean_report["repaired"], false);
    assert_eq!(clean_report["unchanged_records"], 1);
    assert_eq!(dir_entries(&clean_root), clean_before);
    assert_eq!(
        std::fs::read(clean_root.join("events.jsonl")).unwrap(),
        journal_before
    );

    // 3. FIFO at events.jsonl: rejected immediately without blocking.
    let fifo_ctx = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let fifo_path = instance_root(dir.path(), &fifo_ctx.instance).join("events.jsonl");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .unwrap()
            .success()
    );
    let err = feedback::repair(dir.path(), &fifo_ctx.instance)
        .unwrap_err()
        .to_string();
    assert!(err.contains("regular file"), "{err}");
}

#[test]
fn repair_blocks_truncated_rejection_source_prefix_and_allows_agent_report_body_text() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let start = payload(dir.path(), "SessionStart");

    // (a) Without flag: truncated top-level "source":"session-rejec spliced with complete Stop
    // MUST be refused by repair with original journal bytes preserved.
    let ctx_rej = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let root_rej = instance_root(dir.path(), &ctx_rej.instance);
    let journal_rej = root_rej.join("events.jsonl");
    feedback::ingest(
        dir.path(),
        &ctx_rej.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    assert!(!root_rej.join("session-rejected.flag").exists());
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&journal_rej)
        .unwrap();
    f.write_all(br#"{"received_ms":1,"source":"session-rejec"#)
        .unwrap();
    f.write_all(ISSUE61_COMPLETE_STOP).unwrap();
    f.write_all(b"\n").unwrap();
    drop(f);
    let before = std::fs::read(&journal_rej).unwrap();
    let err = feedback::repair(dir.path(), &ctx_rej.instance)
        .unwrap_err()
        .to_string();
    assert!(err.contains("refusing to commit repair"), "{err}");
    assert_eq!(std::fs::read(&journal_rej).unwrap(), before);

    // (b) Explicit agent-report with "session-rejected" in summary (and nested native.source)
    // spliced with complete Stop is NOT falsely blocked; Stop is recovered and prefix quarantined.
    for prefix in [
        br#"{"received_ms":1,"source":"agent-report","event":"progress","native_session_id":"s1","native":{},"summary":"saw session-rejected in log"#.as_slice(),
        br#"{"native":{"source":"session-rejected","note":"a\"b"},"source":"agent-report","summary":"session-rejected"#.as_slice(),
    ] {
        assert_agent_report_prefix_repairs(dir.path(), &start, prefix);
    }
}

fn assert_agent_report_prefix_repairs(registry: &std::path::Path, start: &Value, prefix: &[u8]) {
    use std::io::Write;
    let ctx = feedback::register(registry, registration(registry)).unwrap();
    let journal = instance_root(registry, &ctx.instance).join("events.jsonl");
    feedback::ingest(
        registry,
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(start).unwrap(),
    )
    .unwrap();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .unwrap();
    f.write_all(prefix).unwrap();
    f.write_all(ISSUE61_COMPLETE_STOP).unwrap();
    f.write_all(b"\n").unwrap();
    drop(f);
    let report = feedback::repair(registry, &ctx.instance).unwrap();
    assert_eq!(report["repaired"], true);
    assert_eq!(report["recovered_records"], 1);
    assert_eq!(report["quarantined_fragments"][0]["kind"], "spliced-prefix");
    assert_eq!(
        std::fs::read(
            report["quarantined_fragments"][0]["raw_file"]
                .as_str()
                .unwrap()
        )
        .unwrap(),
        prefix
    );
    feedback::require_unchanged(registry, &ctx).unwrap();
}

#[test]
fn normal_append_preserves_unterminated_complete_rejection_and_refuses_truncated_rejection_tail() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let start = payload(dir.path(), "SessionStart");
    let stop = payload(dir.path(), "Stop");
    let rejection_json = serde_json::to_vec(&feedback::Event {
        received_ms: 1_793_976_500_000,
        source: feedback::REJECTED.into(),
        event: "SessionStart".into(),
        native_session_id: "claude-other-2".into(),
        native: json!({"source":"clear","from":"native-hook","associated_session":"claude-native-1"}),
        summary: None,
    })
    .unwrap();

    // (a) Unterminated complete native rejection (missing only '\n', no flag): subsequent normal
    // Stop append preserves original rejection + '\n' and appends Stop on the next line; halt stays active.
    let ctx_complete = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let root_complete = instance_root(dir.path(), &ctx_complete.instance);
    let journal_complete = root_complete.join("events.jsonl");
    feedback::ingest(
        dir.path(),
        &ctx_complete.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let clean_prefix = std::fs::read(&journal_complete).unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&journal_complete)
        .unwrap()
        .write_all(&rejection_json)
        .unwrap();
    assert!(!root_complete.join("session-rejected.flag").exists());
    feedback::ingest(
        dir.path(),
        &ctx_complete.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&stop).unwrap(),
    )
    .unwrap();
    let after = std::fs::read(&journal_complete).unwrap();
    let mut expected_prefix = clean_prefix;
    expected_prefix.extend_from_slice(&rejection_json);
    expected_prefix.push(b'\n');
    assert!(after.starts_with(&expected_prefix));
    let view = feedback::show(dir.path(), &ctx_complete.instance).unwrap();
    assert_eq!(view["events"].as_array().unwrap().len(), 3);
    assert_eq!(view["events"][1]["source"], feedback::REJECTED);
    assert_eq!(view["events"][2]["event"], "Stop");
    assert!(
        feedback::require_unchanged(dir.path(), &ctx_complete)
            .unwrap_err()
            .to_string()
            .contains("team halted")
    );

    // (b) Explicit repair on unterminated complete native rejection (no flag) also preserves it.
    let ctx_rep = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let journal_rep = instance_root(dir.path(), &ctx_rep.instance).join("events.jsonl");
    feedback::ingest(
        dir.path(),
        &ctx_rep.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&journal_rep)
        .unwrap()
        .write_all(&rejection_json)
        .unwrap();
    let rep = feedback::repair(dir.path(), &ctx_rep.instance).unwrap();
    assert_eq!(rep["repaired"], true);
    assert_eq!(rep["recovered_records"], 1);
    assert!(
        feedback::require_unchanged(dir.path(), &ctx_rep)
            .unwrap_err()
            .to_string()
            .contains("team halted")
    );

    // (c) Unterminated truncated rejection prefix (no flag): normal Stop append refuses to
    // truncate, returns error, and preserves original journal bytes verbatim.
    let ctx_trunc = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let root_trunc = instance_root(dir.path(), &ctx_trunc.instance);
    let journal_trunc = root_trunc.join("events.jsonl");
    feedback::ingest(
        dir.path(),
        &ctx_trunc.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&journal_trunc)
        .unwrap()
        .write_all(br#"{"received_ms":1,"source":"session-rejec"#)
        .unwrap();
    let trunc_before = std::fs::read(&journal_trunc).unwrap();
    let err = feedback::ingest(
        dir.path(),
        &ctx_trunc.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&stop).unwrap(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("refusing to truncate"), "{err}");
    assert_eq!(std::fs::read(&journal_trunc).unwrap(), trunc_before);
    assert!(!root_trunc.join("quarantine").exists());
}

#[test]
fn sandwiched_rejection_in_multi_fragment_bad_line_preserves_halt_and_blocks_unrecoverable() {
    let dir = tempfile::tempdir().unwrap();
    let start = payload(dir.path(), "SessionStart");
    let stop = payload(dir.path(), "Stop");
    let rejection_json = serde_json::to_vec(&feedback::Event {
        received_ms: 1_793_976_500_000,
        source: feedback::REJECTED.into(),
        event: "SessionStart".into(),
        native_session_id: "claude-other-2".into(),
        native: json!({"source":"clear","from":"native-hook","associated_session":"claude-native-1"}),
        summary: None,
    })
    .unwrap();
    let p15 = &ISSUE61_PARTIAL_PREFIX[..15];
    assert_eq!(p15, br#"{"received_ms":"#);

    // (a) Unrecoverable sandwiched rejection fragments (truncated rejection or rejection embedded
    // inside a broken wrapper value) MUST still refuse to commit repair and preserve original bytes.
    let mut p15_trunc_rej = Vec::new();
    p15_trunc_rej.extend_from_slice(p15);
    p15_trunc_rej.extend_from_slice(br#"{"received_ms":1,"source":"session-rejec"#);
    p15_trunc_rej.extend_from_slice(ISSUE61_COMPLETE_STOP);
    p15_trunc_rej.push(b'\n');

    let mut p15_comma_rej = Vec::new();
    p15_comma_rej.extend_from_slice(p15);
    p15_comma_rej.extend_from_slice(&rejection_json);
    p15_comma_rej.extend_from_slice(br#","source":"agent-report"}"#);
    p15_comma_rej.push(b'\n');

    for bad_line in [p15_trunc_rej, p15_comma_rej] {
        assert_multi_fragment_repair_blocked(dir.path(), &start, &bad_line);
    }

    // (b) Complete valid sandwiched rejection events between corrupt fragments are recovered
    // verbatim into events.jsonl by the O(N) scanner, preserving the team halt without flag.
    for prefix in [ISSUE61_PARTIAL_PREFIX, p15] {
        let mut prbs = Vec::new();
        prbs.extend_from_slice(prefix);
        prbs.extend_from_slice(&rejection_json);
        prbs.extend_from_slice(b"{");
        prbs.extend_from_slice(ISSUE61_COMPLETE_STOP);
        prbs.push(b'\n');
        assert_sandwiched_complete_rejection_recovers_and_halts(dir.path(), &start, &prbs, 2);
    }

    let mut closed_before_rej = Vec::new();
    closed_before_rej.extend_from_slice(br#"{"ok":1}"#);
    closed_before_rej.extend_from_slice(&rejection_json);
    closed_before_rej.extend_from_slice(b"{\n");
    assert_sandwiched_complete_rejection_recovers_and_halts(
        dir.path(),
        &start,
        &closed_before_rej,
        1,
    );

    let mut report_then_rej = Vec::new();
    report_then_rej
        .extend_from_slice(br#"{"received_ms":1,"source":"agent-report","summary":"half"#);
    report_then_rej.extend_from_slice(&rejection_json);
    report_then_rej.extend_from_slice(b"{\n");
    assert_sandwiched_complete_rejection_recovers_and_halts(
        dir.path(),
        &start,
        &report_then_rej,
        1,
    );

    // (c) Normal append with an unrecoverable truncated rejection tail MUST refuse to truncate
    // and preserve original journal bytes verbatim.
    let mut p15_trunc_tail = Vec::new();
    p15_trunc_tail.extend_from_slice(p15);
    p15_trunc_tail.extend_from_slice(br#"{"received_ms":1,"source":"session-rejec"#);
    assert_unterminated_tail_append_blocked(dir.path(), &start, &stop, &p15_trunc_tail);
}

fn assert_sandwiched_complete_rejection_recovers_and_halts(
    registry: &std::path::Path,
    start: &Value,
    bad_line: &[u8],
    expected_recovered: usize,
) {
    use std::io::Write;
    let ctx = feedback::register(registry, registration(registry)).unwrap();
    let root = instance_root(registry, &ctx.instance);
    let journal = root.join("events.jsonl");
    feedback::ingest(
        registry,
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(start).unwrap(),
    )
    .unwrap();
    assert!(!root.join("session-rejected.flag").exists());
    std::fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .unwrap()
        .write_all(bad_line)
        .unwrap();
    let report = feedback::repair(registry, &ctx.instance).unwrap();
    assert_eq!(report["repaired"], true);
    assert_eq!(report["recovered_records"], expected_recovered);
    let halt = feedback::require_unchanged(registry, &ctx)
        .unwrap_err()
        .to_string();
    assert!(halt.contains("team halted"), "{halt}");
}

fn assert_unterminated_tail_append_blocked(
    registry: &std::path::Path,
    start: &Value,
    stop: &Value,
    tail: &[u8],
) {
    use std::io::Write;
    let ctx = feedback::register(registry, registration(registry)).unwrap();
    let root = instance_root(registry, &ctx.instance);
    let journal = root.join("events.jsonl");
    feedback::ingest(
        registry,
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(start).unwrap(),
    )
    .unwrap();
    assert!(!root.join("session-rejected.flag").exists());
    std::fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .unwrap()
        .write_all(tail)
        .unwrap();
    let before = std::fs::read(&journal).unwrap();
    let err = feedback::ingest(
        registry,
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(stop).unwrap(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("refusing to truncate"), "{err}");
    assert_eq!(std::fs::read(&journal).unwrap(), before);
    assert!(!root.join("quarantine").exists());
}

fn assert_multi_fragment_repair_blocked(
    registry: &std::path::Path,
    start: &Value,
    bad_line: &[u8],
) {
    use std::io::Write;
    let ctx = feedback::register(registry, registration(registry)).unwrap();
    let root = instance_root(registry, &ctx.instance);
    let journal = root.join("events.jsonl");
    feedback::ingest(
        registry,
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(start).unwrap(),
    )
    .unwrap();
    assert!(!root.join("session-rejected.flag").exists());
    std::fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .unwrap()
        .write_all(bad_line)
        .unwrap();
    let before = std::fs::read(&journal).unwrap();
    let err = feedback::repair(registry, &ctx.instance)
        .unwrap_err()
        .to_string();
    assert!(err.contains("refusing to commit repair"), "{err}");
    assert_eq!(std::fs::read(&journal).unwrap(), before);
}

#[test]
fn truncated_session_start_native_source_is_not_misclassified_as_rejection() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let start = payload(dir.path(), "SessionStart");
    let stop = payload(dir.path(), "Stop");

    // Capture a real serialized SessionStart ("startup") line and truncate right at `"native":{"source":"s`.
    let seed = feedback::register(dir.path(), registration(dir.path())).unwrap();
    feedback::ingest(
        dir.path(),
        &seed.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let start_line =
        std::fs::read_to_string(instance_root(dir.path(), &seed.instance).join("events.jsonl"))
            .unwrap();
    let marker = r#""native":{"source":"s"#;
    let cut = start_line.find(marker).unwrap() + marker.len();
    let trunc_start = &start_line.as_bytes()[..cut];
    assert!(trunc_start.ends_with(marker.as_bytes()));

    // (a) Unterminated tail at `"native":{"source":"s` (no flag): normal Stop append quarantines
    // the partial tail cleanly and succeeds without false rejection block.
    let ctx_app = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let root_app = instance_root(dir.path(), &ctx_app.instance);
    let journal_app = root_app.join("events.jsonl");
    feedback::ingest(
        dir.path(),
        &ctx_app.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    assert!(!root_app.join("session-rejected.flag").exists());
    std::fs::OpenOptions::new()
        .append(true)
        .open(&journal_app)
        .unwrap()
        .write_all(trunc_start)
        .unwrap();
    feedback::ingest(
        dir.path(),
        &ctx_app.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&stop).unwrap(),
    )
    .unwrap();
    feedback::require_unchanged(dir.path(), &ctx_app).unwrap();
    let view = feedback::show(dir.path(), &ctx_app.instance).unwrap();
    assert_eq!(view["events"].as_array().unwrap().len(), 2);
    assert_eq!(view["latest_native_event"]["event"], "Stop");

    // (b) Spliced with complete Stop + LF (no flag): repair recovers Stop and quarantines prefix.
    assert_agent_report_prefix_repairs(dir.path(), &start, trunc_start);

    // (c) Real complete rejection R spliced after `"native":{"source":"s` + `{` + Stop + LF is
    // recovered verbatim (keeping team halted), while a truncated rejection after it is blocked.
    let rejection_json = serde_json::to_vec(&feedback::Event {
        received_ms: 1_793_976_500_000,
        source: feedback::REJECTED.into(),
        event: "SessionStart".into(),
        native_session_id: "claude-other-2".into(),
        native: json!({"source":"clear","from":"native-hook","associated_session":"claude-native-1"}),
        summary: None,
    })
    .unwrap();
    let mut with_rej = Vec::new();
    with_rej.extend_from_slice(trunc_start);
    with_rej.extend_from_slice(&rejection_json);
    with_rej.extend_from_slice(b"{");
    with_rej.extend_from_slice(ISSUE61_COMPLETE_STOP);
    with_rej.push(b'\n');
    assert_sandwiched_complete_rejection_recovers_and_halts(dir.path(), &start, &with_rej, 2);

    let mut with_trunc_rej = Vec::new();
    with_trunc_rej.extend_from_slice(trunc_start);
    with_trunc_rej.extend_from_slice(br#"{"received_ms":1,"source":"session-rejec"#);
    with_trunc_rej.extend_from_slice(ISSUE61_COMPLETE_STOP);
    with_trunc_rej.push(b'\n');
    assert_multi_fragment_repair_blocked(dir.path(), &start, &with_trunc_rej);
}

#[test]
fn repair_recovers_sandwiched_valid_event_handles_large_line_and_dedups_blocked_quarantine() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let start = payload(dir.path(), "SessionStart");

    // 1. Sandwiched valid event <corrupt_A><valid_Stop_B><corrupt_C> recovers Stop verbatim.
    let ctx_mid = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let root_mid = instance_root(dir.path(), &ctx_mid.instance);
    feedback::ingest(
        dir.path(),
        &ctx_mid.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let mut mid_line = Vec::new();
    mid_line.extend_from_slice(ISSUE61_PARTIAL_PREFIX);
    mid_line.extend_from_slice(ISSUE61_COMPLETE_STOP);
    mid_line.extend_from_slice(b"{\"broken\":\n");
    std::fs::OpenOptions::new()
        .append(true)
        .open(root_mid.join("events.jsonl"))
        .unwrap()
        .write_all(&mid_line)
        .unwrap();
    let report = feedback::repair(dir.path(), &ctx_mid.instance).unwrap();
    assert_eq!(report["repaired"], true);
    assert_eq!(report["recovered_records"], 1);
    let view = feedback::show(dir.path(), &ctx_mid.instance).unwrap();
    assert_eq!(view["events"].as_array().unwrap().len(), 2);
    assert_eq!(view["latest_native_event"]["event"], "Stop");

    // 2. Large adversarial spliced line (128 KiB of '{' + valid Stop) completes in O(N) time.
    let ctx_big = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let root_big = instance_root(dir.path(), &ctx_big.instance);
    feedback::ingest(
        dir.path(),
        &ctx_big.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let mut big_line = vec![b'{'; 131_072];
    big_line.extend_from_slice(ISSUE61_COMPLETE_STOP);
    big_line.push(b'\n');
    std::fs::OpenOptions::new()
        .append(true)
        .open(root_big.join("events.jsonl"))
        .unwrap()
        .write_all(&big_line)
        .unwrap();
    let t0 = std::time::Instant::now();
    let big_rep = feedback::repair(dir.path(), &ctx_big.instance).unwrap();
    assert_eq!(big_rep["repaired"], true);
    assert_eq!(big_rep["recovered_records"], 1);
    assert!(t0.elapsed() < std::time::Duration::from_secs(2));

    // 3. Repeated blocked repair reuses one content-hashed quarantine snapshot (zero disk bloat).
    let ctx_dup = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let root_dup = instance_root(dir.path(), &ctx_dup.instance);
    feedback::ingest(
        dir.path(),
        &ctx_dup.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(root_dup.join("events.jsonl"))
        .unwrap()
        .write_all(b"{\"received_ms\":1,\"source\":\"session-rejec\n")
        .unwrap();
    for _ in 0..5 {
        let err = feedback::repair(dir.path(), &ctx_dup.instance)
            .unwrap_err()
            .to_string();
        assert!(err.contains("refusing to commit repair"), "{err}");
    }
    let qdirs: Vec<_> = std::fs::read_dir(root_dup.join("quarantine"))
        .unwrap()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(qdirs.len(), 1);
    let qname = qdirs[0].file_name().to_string_lossy().into_owned();
    assert!(qname.starts_with("blocked-"), "{qname}");
}

#[test]
fn feedback_show_summary_is_zero_write_readonly_sanitized_and_rejects_bad_flags() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let ctx = feedback::register(dir.path(), registration(dir.path())).unwrap();
    let root = instance_root(dir.path(), &ctx.instance);
    ingest_session_and_report(dir.path(), &ctx.instance);
    let _ = std::fs::remove_file(root.join("operation.lock"));
    let before = dir_entries(&root);
    assert!(!before.contains(&"operation.lock".to_string()));

    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o500)).unwrap();
    let output = run_feedback_show_cli(dir.path(), &ctx.instance, &["--summary"]);
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let after = dir_entries(&root);
    assert_eq!(before, after);
    assert!(!root.join("operation.lock").exists());

    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_summary_sanitized_fields(&doc);
    assert_legacy_show_compatible(dir.path(), &ctx.instance);
    assert_feedback_show_bad_flags_rejected(dir.path(), &ctx.instance);
}

fn ingest_session_and_report(registry: &std::path::Path, instance: &str) {
    let start = payload(registry, "SessionStart");
    let stop = payload(registry, "Stop");
    for ev in [&start, &stop] {
        feedback::ingest(
            registry,
            instance,
            &AgentKind::Claude,
            &serde_json::to_vec(ev).unwrap(),
        )
        .unwrap();
    }
    feedback::report(
        registry,
        instance,
        "claude-native-1",
        "agent",
        "complete",
        "SECRET_REPORT_BODY_DO_NOT_LEAK",
    )
    .unwrap();
}

fn run_feedback_show_cli(
    registry: &std::path::Path,
    instance: &str,
    extra: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_crewmoor"));
    cmd.args(["feedback", "show", registry.to_str().unwrap(), instance]);
    cmd.args(extra);
    cmd.output().unwrap()
}

fn assert_summary_sanitized_fields(doc: &Value) {
    assert_eq!(doc["agent_state"], "unknown");
    assert_eq!(doc["session_registered"], true);
    assert_eq!(doc["native_session"], "claude-native-1");
    assert_eq!(doc["latest_native_event"]["event"], "Stop");
    assert_eq!(doc["latest_native_event"]["source"], "native-hook");
    assert_eq!(doc["latest_business_report"]["event"], "complete");
    assert_eq!(doc["latest_business_report"]["source"], "agent-report");
    assert_eq!(doc["halt"]["status"], "not_halted");
    assert_eq!(doc["incomplete"], false);
    assert!(doc.get("events").is_none());
    let text = doc.to_string();
    for secret in [
        "SECRET_REPORT_BODY_DO_NOT_LEAK",
        "SECRET_PROMPT",
        "\"native\":",
    ] {
        assert!(!text.contains(secret), "leaked {secret} in {text}");
    }
}

fn assert_legacy_show_compatible(registry: &std::path::Path, instance: &str) {
    let output = run_feedback_show_cli(registry, instance, &[]);
    assert!(output.status.success());
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["events"].as_array().unwrap().len(), 3);
    assert_eq!(
        doc["latest_business_report"]["summary"],
        "SECRET_REPORT_BODY_DO_NOT_LEAK"
    );
}

fn assert_feedback_show_bad_flags_rejected(registry: &std::path::Path, instance: &str) {
    for bad in [
        vec!["--summary", "--summary"],
        vec!["--unknown"],
        vec!["--json"],
        vec!["extra-arg"],
    ] {
        let out = run_feedback_show_cli(registry, instance, &bad);
        assert!(!out.status.success(), "expected failure for {bad:?}");
    }
}

#[test]
fn feedback_show_summary_streams_long_opencode_journal_and_marks_unterminated_tail() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let mut reg = registration(dir.path());
    reg.agent = AgentKind::OpenCode;
    reg.native_session_id = Some("oc-main-1".into());
    let ctx = feedback::register(dir.path(), reg).unwrap();
    let root = instance_root(dir.path(), &ctx.instance);
    let journal = root.join("events.jsonl");

    let mut file = std::fs::File::create(&journal).unwrap();
    write_opencode_long_journal(&mut file);
    file.write_all(br#"{"received_ms":999,"source":"native-sse","event":"partial"#)
        .unwrap();
    drop(file);

    let out = run_feedback_show_cli(dir.path(), &ctx.instance, &["--summary"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["incomplete"], false);
    assert_eq!(doc["native_session"], "oc-main-1");
    assert_eq!(doc["latest_native_event"]["event"], "session.idle");
    assert_eq!(doc["latest_native_event"]["source"], "native-sse");
    assert_eq!(doc["journal"]["completed_lines"], 302);
    assert_eq!(doc["journal"]["unterminated_trailing_line"], true);
    assert!(doc["journal"].get("corrupt_line").is_none());
}

fn write_opencode_long_journal(file: &mut std::fs::File) {
    use std::io::Write;
    let create = json!({
        "received_ms": 1,
        "source": "native-api",
        "event": "session.create",
        "native_session_id": "oc-main-1",
        "native": {"token": "SECRET_OPENCODE_TOKEN"}
    });
    file.write_all(format!("{create}\n").as_bytes()).unwrap();
    for idx in 0..300u64 {
        let ev = json!({
            "received_ms": idx + 2,
            "source": "native-sse",
            "event": "session.idle",
            "native_session_id": "oc-main-1",
            "native": {}
        });
        file.write_all(format!("{ev}\n").as_bytes()).unwrap();
    }
    let foreign = json!({
        "received_ms": 500,
        "source": "native-sse",
        "event": "foreign.event",
        "native_session_id": "oc-other-99",
        "native": {}
    });
    file.write_all(format!("{foreign}\n").as_bytes()).unwrap();
}

#[test]
fn feedback_show_summary_separates_halt_report_rejection_hook_rejection_and_corrupt_lines() {
    let dir = tempfile::tempdir().unwrap();
    assert_summary_flag_only_halt(dir.path());
    assert_summary_report_and_hook_rejections_not_halt(dir.path());
    assert_summary_corrupt_line_unknown_vs_preserved_halt(dir.path());
    assert_summary_corrupt_session_and_non_regular_journal(dir.path());
}

fn assert_summary_flag_only_halt(registry: &std::path::Path) {
    let ctx = feedback::register(registry, registration(registry)).unwrap();
    let root = instance_root(registry, &ctx.instance);
    std::fs::write(root.join("session-rejected.flag"), b"1").unwrap();
    let out = run_feedback_show_cli(registry, &ctx.instance, &["--summary"]);
    assert!(out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["halt"]["status"], "halted");
    assert_eq!(doc["halt"]["session_rejected_flag"], true);
    assert_eq!(doc["halt"]["native_hook_session_rejected"], false);
    assert_eq!(doc["incomplete"], false);
}

fn assert_summary_report_and_hook_rejections_not_halt(registry: &std::path::Path) {
    let ctx = feedback::register(registry, registration(registry)).unwrap();
    let start = payload(registry, "SessionStart");
    feedback::ingest(
        registry,
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    assert!(
        feedback::report(
            registry,
            &ctx.instance,
            "foreign-session",
            "agent",
            "progress",
            "wrong session report"
        )
        .is_err()
    );
    assert!(feedback::ingest(registry, &ctx.instance, &AgentKind::Claude, b"not json").is_err());

    let out = run_feedback_show_cli(registry, &ctx.instance, &["--summary"]);
    assert!(out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["halt"]["status"], "not_halted");
    assert_eq!(
        doc["latest_report_session_rejection"]["from"],
        "agent-report"
    );
    assert_eq!(doc["latest_hook_rejection"]["source"], "hook-rejected");
    assert_eq!(doc["latest_hook_rejection"]["reason"], "invalid-input");
    assert_eq!(doc["incomplete"], false);
}

fn assert_summary_corrupt_line_unknown_vs_preserved_halt(registry: &std::path::Path) {
    use std::io::Write;
    let ctx = feedback::register(registry, registration(registry)).unwrap();
    let root = instance_root(registry, &ctx.instance);
    let start = payload(registry, "SessionStart");
    feedback::ingest(
        registry,
        &ctx.instance,
        &AgentKind::Claude,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(root.join("events.jsonl"))
        .unwrap()
        .write_all(
            b"{\"received_ms\":\"SECRET_JOURNAL_TOKEN\",\"source\":\"native-hook\",\"event\":\"Stop\",\"native_session_id\":\"claude-native-1\",\"native\":{}}\n",
        )
        .unwrap();

    let out_unknown = run_feedback_show_cli(registry, &ctx.instance, &["--summary"]);
    assert!(!out_unknown.status.success());
    let stdout_text = String::from_utf8_lossy(&out_unknown.stdout);
    let stderr_text = String::from_utf8_lossy(&out_unknown.stderr);
    assert!(
        !stdout_text.contains("SECRET_JOURNAL_TOKEN"),
        "{stdout_text}"
    );
    assert!(
        !stderr_text.contains("SECRET_JOURNAL_TOKEN"),
        "{stderr_text}"
    );
    let doc_unknown: Value = serde_json::from_slice(&out_unknown.stdout).unwrap();
    assert_eq!(doc_unknown["incomplete"], true);
    assert_eq!(doc_unknown["journal"]["corrupt_line"], 2);
    assert_eq!(doc_unknown["latest_native_event"]["event"], "SessionStart");
    assert_eq!(doc_unknown["halt"]["status"], "unknown");

    // Adding native-hook session rejection after the corrupt line preserves halt evidence
    // while still reporting corrupt line 2 and exiting non-zero.
    let mut foreign = payload(registry, "SessionStart");
    foreign["session_id"] = json!("claude-foreign-2");
    assert!(
        feedback::ingest(
            registry,
            &ctx.instance,
            &AgentKind::Claude,
            &serde_json::to_vec(&foreign).unwrap()
        )
        .is_err()
    );
    let _ = std::fs::remove_file(root.join("session-rejected.flag"));
    let out_halted = run_feedback_show_cli(registry, &ctx.instance, &["--summary"]);
    assert!(!out_halted.status.success());
    let doc_halted: Value = serde_json::from_slice(&out_halted.stdout).unwrap();
    assert_eq!(doc_halted["incomplete"], true);
    assert_eq!(doc_halted["journal"]["corrupt_line"], 2);
    assert_eq!(doc_halted["halt"]["status"], "halted");
    assert_eq!(doc_halted["halt"]["native_hook_session_rejected"], true);
}

fn assert_summary_corrupt_session_and_non_regular_journal(registry: &std::path::Path) {
    let ctx = feedback::register(registry, registration(registry)).unwrap();
    let root = instance_root(registry, &ctx.instance);
    std::fs::write(root.join("native-session.json"), b"not-json").unwrap();
    std::fs::create_dir(root.join("events.jsonl")).unwrap();
    let out = run_feedback_show_cli(registry, &ctx.instance, &["--summary"]);
    assert!(!out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["incomplete"], true);
    assert_eq!(doc["halt"]["status"], "unknown");
}

#[test]
fn feedback_show_summary_preserves_stop_fully_idle_tristate() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = registration(dir.path());
    reg.agent = AgentKind::Antigravity;
    let ctx = feedback::register(dir.path(), reg).unwrap();
    let start = json!({
        "conversationId": "agy-conv-idle",
        "cwd": dir.path(),
        "hookEventName": "SessionStart"
    });
    feedback::ingest(
        dir.path(),
        &ctx.instance,
        &AgentKind::Antigravity,
        &serde_json::to_vec(&start).unwrap(),
    )
    .unwrap();
    let out_start = run_feedback_show_cli(dir.path(), &ctx.instance, &["--summary"]);
    assert!(out_start.status.success());
    let doc_start: Value = serde_json::from_slice(&out_start.stdout).unwrap();
    assert_eq!(doc_start["latest_native_event"]["event"], "SessionStart");
    assert!(doc_start["latest_native_event"]["fully_idle"].is_null());

    for (raw_idle, expected) in [
        (Some(false), json!(false)),
        (Some(true), json!(true)),
        (None, json!(null)),
    ] {
        let mut stop = json!({
            "conversationId": "agy-conv-idle",
            "cwd": dir.path(),
            "hookEventName": "Stop"
        });
        if let Some(idle) = raw_idle {
            stop["fullyIdle"] = json!(idle);
        }
        feedback::ingest(
            dir.path(),
            &ctx.instance,
            &AgentKind::Antigravity,
            &serde_json::to_vec(&stop).unwrap(),
        )
        .unwrap();
        let out = run_feedback_show_cli(dir.path(), &ctx.instance, &["--summary"]);
        assert!(out.status.success());
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["latest_native_event"]["event"], "Stop");
        assert!(
            doc["latest_native_event"]
                .as_object()
                .unwrap()
                .contains_key("fully_idle")
        );
        assert_eq!(doc["latest_native_event"]["fully_idle"], expected);
    }

    feedback::report(
        dir.path(),
        &ctx.instance,
        "agy-conv-idle",
        "agent",
        "progress",
        "working",
    )
    .unwrap();
    let out_rep = run_feedback_show_cli(dir.path(), &ctx.instance, &["--summary"]);
    assert!(out_rep.status.success());
    let doc_rep: Value = serde_json::from_slice(&out_rep.stdout).unwrap();
    assert!(
        !doc_rep["latest_business_report"]
            .as_object()
            .unwrap()
            .contains_key("fully_idle")
    );
}
