//! Integration tests for Issue #74: per-binding receipt persistence and read-only message query.
use super::{Fixture, agent, dir_entries, request, run_send_cli_stdin, write_binding_json};
use crewmoor::{
    feedback,
    message::{self, Message, Transport},
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn run_query(args: &[&str], tmpdir: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(args)
        .env("TMPDIR", tmpdir)
        .output()
        .unwrap()
}

fn send_stdin(fixture: &Fixture, bp: &str, msg: &Message) -> std::process::Output {
    let payload = serde_json::to_vec(msg).unwrap();
    let bad_tmp = fixture.dir.path().join("query-no-tmp");
    run_send_cli_stdin(
        &["message", "send", "--compact", bp, "-"],
        &payload,
        fixture.dir.path(),
        &bad_tmp,
    )
}

#[test]
fn query_shows_channel_accepted_without_reply_and_never_records_body_or_claims_completion() {
    let fixture = Fixture::new();
    let (_, binding_path) = write_binding_json(&fixture, "binding-q1.json");
    let bp = binding_path.to_str().unwrap();
    let msg = Message {
        id: "req-74-accepted".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "SECRET_BODY_MARKER_74 must never enter receipt log".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let sent = send_stdin(&fixture, bp, &msg);
    assert!(sent.status.success());

    // Receipt log stores minimal metadata only — never message content.
    let log_path = message::receipt_log_path(&binding_path).unwrap();
    let raw_log = fs::read_to_string(&log_path).unwrap();
    assert!(!raw_log.contains("SECRET_BODY_MARKER_74"), "{raw_log}");

    let bad_tmp = fixture.dir.path().join("query-no-tmp");
    let out = run_query(&["message", "query", bp, "req-74-accepted"], &bad_tmp);
    assert!(out.status.success());
    let view: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(view["team"], "message-test");
    assert_eq!(view["message_id"], "req-74-accepted");
    assert_eq!(view["from"], "dispatcher");
    assert_eq!(view["to"], "worker");
    assert_eq!(view["delivery"]["status"], "channel_accepted");
    assert_eq!(view["delivery"]["transport"], "accepted");
    assert_eq!(view["delivery"]["receipts"].as_array().unwrap().len(), 1);
    assert_eq!(view["reply"]["status"], "not_found");
    assert_eq!(view["reply"]["count"], 0);
    assert_eq!(view["business_completion"], "unknown");

    let compact = run_query(
        &["message", "query", "--compact", bp, "req-74-accepted"],
        &bad_tmp,
    );
    assert!(compact.status.success());
    let text = String::from_utf8(compact.stdout).unwrap();
    assert!(text.contains("dispatcher → worker"), "{text}");
    assert!(text.contains("原生通道已接收"), "{text}");
    assert!(text.contains("未找到关联回复"), "{text}");
    assert!(text.contains("业务完成：unknown"), "{text}");
}

#[test]
fn query_preserves_unconfirmed_receipt_when_correlated_reply_arrives_and_isolates_unrelated() {
    let fixture = Fixture::new();
    let (_, binding_path) = write_binding_json(&fixture, "binding-q2.json");
    let bp = binding_path.to_str().unwrap();
    let bad_tmp = fixture.dir.path().join("query-no-tmp");

    // 1. Send original request under post-submit failure -> recorded as unconfirmed.
    let mut state = json!({
        "w1:p1": agent("codex", "codex-1", "w1:p1", "term_one"),
        "w1:p2": agent("claude", "claude-1", "w1:p2", "term_two"),
        "prompt_failure": true
    });
    fixture.state(&state);
    let orig = Message {
        id: "req-74-unc".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "dispatch under flaky connection".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let unc = send_stdin(&fixture, bp, &orig);
    assert!(!unc.status.success());

    let before = run_query(&["message", "query", bp, "req-74-unc"], &bad_tmp);
    assert!(before.status.success());
    let before_json: Value = serde_json::from_slice(&before.stdout).unwrap();
    assert_eq!(before_json["delivery"]["status"], "unconfirmed");
    assert_eq!(before_json["reply"]["status"], "not_found");

    // 2. Send non-matching messages: no reply_to, different reply_to, wrong direction, rejected reply.
    state.as_object_mut().unwrap().remove("prompt_failure");
    fixture.state(&state);
    send_unrelated_and_wrong_direction(&fixture, bp);

    // 3. Worker sends exact correlated reply; query must preserve BOTH unconfirmed + reply.
    let good_reply = Message {
        id: "reply-74-match".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some("req-74-unc".into()),
        content: "received original and replied".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(send_stdin(&fixture, bp, &good_reply).status.success());

    // 4. Foreign team/binding with identical message ID (including same instances, different team) must never leak in.
    inject_foreign_team_reply(&binding_path, "req-74-unc");
    inject_same_instance_other_team_reply(&binding_path, &fixture.binding(), "req-74-unc");

    let after = run_query(&["message", "query", bp, "req-74-unc", "--json"], &bad_tmp);
    assert!(after.status.success());
    let after_json: Value = serde_json::from_slice(&after.stdout).unwrap();
    assert_eq!(after_json["delivery"]["status"], "unconfirmed");
    assert_eq!(
        after_json["delivery"]["receipts"][0]["delivery"],
        "unconfirmed"
    );
    assert_eq!(after_json["reply"]["status"], "found");
    assert_eq!(after_json["reply"]["count"], 1);
    assert_eq!(after_json["reply"]["replies"][0]["id"], "reply-74-match");
    assert_eq!(after_json["reply"]["replies"][0]["from"], "worker");
    assert_eq!(after_json["reply"]["replies"][0]["to"], "dispatcher");
    assert_eq!(after_json["business_completion"], "unknown");

    let compact = run_query(
        &["message", "query", bp, "req-74-unc", "--compact"],
        &bad_tmp,
    );
    assert!(compact.status.success());
    let text = String::from_utf8(compact.stdout).unwrap();
    assert!(text.contains("投递未确认"), "{text}");
    assert!(text.contains("已找到关联回复"), "{text}");
    assert!(
        text.contains("reply-74-match (worker → dispatcher)"),
        "{text}"
    );
}

fn send_unrelated_and_wrong_direction(fixture: &Fixture, bp: &str) {
    let unrelated = Message {
        id: "worker-no-reply-to".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "unrelated worker status".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(send_stdin(fixture, bp, &unrelated).status.success());

    let other_id = Message {
        id: "worker-other-reply".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some("some-other-req".into()),
        content: "reply to another request".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(send_stdin(fixture, bp, &other_id).status.success());

    let wrong_dir = Message {
        id: "disp-wrong-dir".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some("req-74-unc".into()),
        content: "same sender cannot count as recipient reply".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(send_stdin(fixture, bp, &wrong_dir).status.success());

    // A rejected-before-submit reply must never count as a found reply.
    let blocked_state = json!({
        "w1:p1": agent("codex", "codex-1", "w1:p1", "term_one"),
        "w1:p2": agent("claude", "claude-1", "w1:p2", "term_two"),
        "prompt_failure": "agent_blocked"
    });
    fixture.state(&blocked_state);
    let rejected_reply = Message {
        id: "worker-rejected-reply".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some("req-74-unc".into()),
        content: "blocked reply".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(!send_stdin(fixture, bp, &rejected_reply).status.success());

    let normal_state = json!({
        "w1:p1": agent("codex", "codex-1", "w1:p1", "term_one"),
        "w1:p2": agent("claude", "claude-1", "w1:p2", "term_two")
    });
    fixture.state(&normal_state);
}

fn inject_foreign_team_reply(binding_path: &Path, message_id: &str) {
    use std::io::Write;
    let foreign_fixture = Fixture::new();
    let (_, foreign_bp) = write_binding_json(&foreign_fixture, "foreign-binding.json");
    let foreign_msg = Message {
        id: message_id.into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "same id in another binding".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(
        send_stdin(&foreign_fixture, foreign_bp.to_str().unwrap(), &foreign_msg)
            .status
            .success()
    );
    let foreign_reply = Message {
        id: "foreign-reply-id".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some(message_id.into()),
        content: "foreign reply".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(
        send_stdin(
            &foreign_fixture,
            foreign_bp.to_str().unwrap(),
            &foreign_reply
        )
        .status
        .success()
    );
    let foreign_log = fs::read(message::receipt_log_path(&foreign_bp).unwrap()).unwrap();
    let mut orig_log = fs::OpenOptions::new()
        .append(true)
        .open(message::receipt_log_path(binding_path).unwrap())
        .unwrap();
    orig_log.write_all(&foreign_log).unwrap();
}

fn inject_same_instance_other_team_reply(
    binding_path: &Path,
    binding: &message::Binding,
    message_id: &str,
) {
    use std::io::Write;
    let record = json!({
        "recorded_ms": 999_999u64,
        "team": "other-team-only",
        "dispatcher_instance": binding.dispatcher.context.instance,
        "worker_instance": binding.worker.context.instance,
        "id": "same-inst-other-team-reply",
        "from": "worker",
        "to": "dispatcher",
        "reply_to": message_id,
        "delivery": "channel_accepted",
        "transport": "accepted"
    });
    let mut orig_log = fs::OpenOptions::new()
        .append(true)
        .open(message::receipt_log_path(binding_path).unwrap())
        .unwrap();
    let line = format!("{record}\n");
    orig_log.write_all(line.as_bytes()).unwrap();
}

#[test]
fn query_separates_rejected_before_submit_from_no_record() {
    let fixture = Fixture::new();
    let (_, binding_path) = write_binding_json(&fixture, "binding-q3.json");
    let bp = binding_path.to_str().unwrap();
    let bad_tmp = fixture.dir.path().join("query-no-tmp");

    // No receipt log yet -> no_record, zero files created.
    let no_log = run_query(&["message", "query", bp, "legacy-id-1"], &bad_tmp);
    assert!(no_log.status.success());
    let no_log_json: Value = serde_json::from_slice(&no_log.stdout).unwrap();
    assert_eq!(no_log_json["delivery"]["status"], "no_record");
    assert!(no_log_json["from"].is_null());
    assert!(no_log_json["to"].is_null());
    assert!(!message::receipt_log_path(&binding_path).unwrap().exists());

    // Pre-submit session mismatch rejection -> rejected_before_submit (not merged with no_record).
    let changed = json!({
        "w1:p1": agent("codex", "codex-1", "w1:p1", "term_one"),
        "w1:p2": agent("claude", "claude-changed", "w1:p2", "term_two")
    });
    fixture.state(&changed);
    let rejected_msg = Message {
        id: "req-74-rej".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "should reject before submit".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(!send_stdin(&fixture, bp, &rejected_msg).status.success());
    fixture.no_submission();

    let rej_out = run_query(&["message", "query", bp, "req-74-rej"], &bad_tmp);
    assert!(rej_out.status.success());
    let rej_json: Value = serde_json::from_slice(&rej_out.stdout).unwrap();
    assert_eq!(rej_json["delivery"]["status"], "rejected_before_submit");
    assert_eq!(rej_json["delivery"]["failure_kind"], "session_changed");
    assert_eq!(rej_json["from"], "dispatcher");
    assert_eq!(rej_json["to"], "worker");
    assert_eq!(
        rej_json["delivery"]["receipts"].as_array().unwrap().len(),
        1
    );

    let rej_compact = run_query(
        &["message", "query", "--compact", bp, "req-74-rej"],
        &bad_tmp,
    );
    assert!(rej_compact.status.success());
    let rej_text = String::from_utf8(rej_compact.stdout).unwrap();
    assert!(rej_text.contains("提交前明确拒绝"), "{rej_text}");
    assert!(rej_text.contains("[session_changed]"), "{rej_text}");

    // Another unseen ID in the same log still reports no_record (distinct from rejected).
    let missing_out = run_query(&["message", "query", bp, "never-sent-id"], &bad_tmp);
    assert!(missing_out.status.success());
    let missing_json: Value = serde_json::from_slice(&missing_out.stdout).unwrap();
    assert_eq!(missing_json["delivery"]["status"], "no_record");
    assert!(
        missing_json["delivery"]["receipts"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn repeated_query_is_readonly_zero_write_no_side_effects_and_readonly_dir_send_still_works() {
    let fixture = Fixture::new();
    let ro_dir = fixture.dir.path().join("readonly-binding-dir");
    fs::create_dir(&ro_dir).unwrap();
    let binding = fixture.binding();
    let binding_path = ro_dir.join("binding.json");
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();

    let bp = binding_path.to_str().unwrap();
    let bad_tmp = fixture.dir.path().join("readonly-no-tmp");
    let entries_before = dir_entries(&ro_dir);

    // Query on read-only dir with no receipt log: succeeds repeatedly with zero writes & no prompt.
    let first = run_query(&["message", "query", bp, "req-ro"], &bad_tmp);
    let second = run_query(&["message", "query", "--compact", bp, "req-ro"], &bad_tmp);
    assert!(first.status.success());
    assert!(second.status.success());
    assert_eq!(
        first.stdout,
        run_query(&["message", "query", bp, "req-ro"], &bad_tmp).stdout
    );
    assert_eq!(dir_entries(&ro_dir), entries_before);
    assert!(!bad_tmp.exists());
    fixture.no_submission();

    // Sending via stdin with binding inside a read-only dir still succeeds (#57 compatibility).
    let payload = serde_json::to_vec(&request()).unwrap();
    let sent = run_send_cli_stdin(
        &["message", "send", "--compact", bp, "-"],
        &payload,
        &ro_dir,
        &bad_tmp,
    );
    assert!(
        sent.status.success(),
        "{}",
        String::from_utf8_lossy(&sent.stderr)
    );
    assert_eq!(dir_entries(&ro_dir), entries_before);

    // Clear submitted marker and verify repeated query still triggers zero prompts or hooks.
    let _ = fs::remove_file(fixture.config.socket.with_extension("submitted"));
    let view_before = feedback::show(fixture.dir.path(), &binding.worker.context.instance).unwrap();
    assert!(
        run_query(&["message", "query", bp, "request-9-1"], &bad_tmp)
            .status
            .success()
    );
    fixture.no_submission();
    let view_after = feedback::show(fixture.dir.path(), &binding.worker.context.instance).unwrap();
    assert_eq!(view_before["events"], view_after["events"]);

    fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn query_reports_sanitized_corrupt_lines_marks_unterminated_tail_and_rejects_fifo_and_bad_args() {
    let fixture = Fixture::new();
    let (_, binding_path) = write_binding_json(&fixture, "binding-q5.json");
    let bp = binding_path.to_str().unwrap();
    let bad_tmp = fixture.dir.path().join("query-no-tmp");
    assert!(send_stdin(&fixture, bp, &request()).status.success());

    // Unterminated trailing fragment is excluded (not treated as corrupt) and flagged.
    let log_path = message::receipt_log_path(&binding_path).unwrap();
    let orig_bytes = fs::read(&log_path).unwrap();
    let mut with_tail = orig_bytes.clone();
    with_tail.extend_from_slice(br#"{"recorded_ms":1,"team":"partial"#);
    fs::write(&log_path, &with_tail).unwrap();
    let tail_out = run_query(&["message", "query", bp, "request-9-1"], &bad_tmp);
    assert!(tail_out.status.success());
    let tail_json: Value = serde_json::from_slice(&tail_out.stdout).unwrap();
    assert_eq!(tail_json["unterminated_trailing_line"], true);
    assert_eq!(tail_json["delivery"]["status"], "channel_accepted");
    let tail_compact = run_query(
        &["message", "query", "--compact", bp, "request-9-1"],
        &bad_tmp,
    );
    assert!(
        String::from_utf8(tail_compact.stdout)
            .unwrap()
            .contains("未换行")
    );

    // Corrupt completed line fails with exact path, 1-based line number, and sanitized error.
    let mut corrupt = orig_bytes.clone();
    corrupt.extend_from_slice(b"{\"recorded_ms\":\"SECRET_CORRUPT_RECEIPT\"}\n");
    fs::write(&log_path, &corrupt).unwrap();
    let corrupt_out = run_query(&["message", "query", bp, "request-9-1"], &bad_tmp);
    assert!(!corrupt_out.status.success());
    let corrupt_err = String::from_utf8_lossy(&corrupt_out.stderr);
    assert!(
        corrupt_err.contains(&log_path.display().to_string()),
        "{corrupt_err}"
    );
    assert!(corrupt_err.contains("at line 2"), "{corrupt_err}");
    assert!(
        !corrupt_err.contains("SECRET_CORRUPT_RECEIPT"),
        "{corrupt_err}"
    );

    assert_corrupt_variants_and_fifo(&fixture, &binding_path, &log_path, &orig_bytes, &bad_tmp);
    assert_bad_query_cli_args(bp, &bad_tmp);
}

fn assert_corrupt_variants_and_fifo(
    fixture: &Fixture,
    binding_path: &Path,
    log_path: &Path,
    orig_bytes: &[u8],
    bad_tmp: &Path,
) {
    let bp = binding_path.to_str().unwrap();
    let bad_lines: &[&[u8]] = &[
        b"\xff\xfe\n",
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"channel_accepted\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"channel_accepted\",\"transport\":\"SECRET_RAW_STDERR\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"channel_accepted\",\"transport\":\"rejected\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"unconfirmed\",\"transport\":\"accepted\",\"failure_kind\":\"timeout\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"unconfirmed\",\"failure_kind\":\"SECRET_FAILURE_RAW\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"rejected_before_submit\",\"failure_kind\":\"timeout\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"unconfirmed\",\"failure_kind\":\"role_invalid\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"reply_to\":\"m1\",\"delivery\":\"unconfirmed\",\"failure_kind\":\"timeout\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"unconfirmed\",\"failure_kind\":\"timeout\"}\n",
    ];
    for line in bad_lines {
        let mut data = orig_bytes.to_vec();
        data.extend_from_slice(line);
        fs::write(log_path, &data).unwrap();
        let out = run_query(&["message", "query", bp, "request-9-1"], bad_tmp);
        assert!(!out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("at line 2"), "{stderr}");
        assert!(!stdout.contains("SECRET_RAW_STDERR"), "{stdout}");
        assert!(!stderr.contains("SECRET_RAW_STDERR"), "{stderr}");
        assert!(!stdout.contains("SECRET_FAILURE_RAW"), "{stdout}");
        assert!(!stderr.contains("SECRET_FAILURE_RAW"), "{stderr}");
    }

    // Unpaired FIFO at receipt log or binding path must fail immediately without blocking.
    fs::remove_file(log_path).unwrap();
    mkfifo(log_path);
    let fifo_log = run_query(&["message", "query", bp, "request-9-1"], bad_tmp);
    assert!(!fifo_log.status.success());
    assert!(String::from_utf8_lossy(&fifo_log.stderr).contains("not a regular file"));

    let fifo_binding = fixture.dir.path().join("fifo-binding.json");
    mkfifo(&fifo_binding);
    let fifo_b = run_query(
        &["message", "query", fifo_binding.to_str().unwrap(), "req-1"],
        bad_tmp,
    );
    assert!(!fifo_b.status.success());
    assert!(String::from_utf8_lossy(&fifo_b.stderr).contains("not a regular file"));
}

fn assert_bad_query_cli_args(bp: &str, bad_tmp: &Path) {
    let invalid_cases: &[&[&str]] = &[
        &["message", "query"],
        &["message", "query", bp],
        &["message", "query", "--compact", "--json", bp, "req-1"],
        &["message", "query", "--compact", "--compact", bp, "req-1"],
        &["message", "query", "--unknown", bp, "req-1"],
        &["message", "query", bp, "req-1", "extra"],
        &["message", "query", bp, ""],
        &["message", "query", bp, "bad\nid"],
    ];
    for args in invalid_cases {
        let out = run_query(args, bad_tmp);
        assert!(!out.status.success(), "expected failure for {args:?}");
    }
}

fn mkfifo(path: &Path) {
    let status = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success(), "mkfifo failed for {}", path.display());
}

#[test]
fn query_groups_multi_direction_and_same_direction_retries_without_hiding_unconfirmed() {
    let fixture = Fixture::new();
    let (_, binding_path) = write_binding_json(&fixture, "binding-multi.json");
    let bp = binding_path.to_str().unwrap();
    let bad_tmp = fixture.dir.path().join("query-no-tmp");

    // 1. M(dispatcher -> worker, unconfirmed) + R(worker -> dispatcher, accepted) + M(dispatcher -> other, rejected).
    let mut state = json!({
        "w1:p1": agent("codex", "codex-1", "w1:p1", "term_one"),
        "w1:p2": agent("claude", "claude-1", "w1:p2", "term_two"),
        "prompt_failure": true
    });
    fixture.state(&state);
    let m_worker = Message {
        id: "m-multi-1".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "first attempt".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(!send_stdin(&fixture, bp, &m_worker).status.success());

    state.as_object_mut().unwrap().remove("prompt_failure");
    fixture.state(&state);
    let reply = Message {
        id: "r-multi-1".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some("m-multi-1".into()),
        content: "worker reply".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(send_stdin(&fixture, bp, &reply).status.success());

    let m_other = Message {
        id: "m-multi-1".into(),
        from: "dispatcher".into(),
        to: "other".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "misaddressed reuse".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(!send_stdin(&fixture, bp, &m_other).status.success());

    let q1 = run_query(&["message", "query", bp, "m-multi-1"], &bad_tmp);
    assert!(q1.status.success());
    let j1: Value = serde_json::from_slice(&q1.stdout).unwrap();
    assert_eq!(j1["from"], "dispatcher");
    assert_eq!(j1["to"], "worker");
    assert_eq!(j1["delivery"]["status"], "unconfirmed");
    assert_eq!(j1["delivery"]["had_unconfirmed"], true);
    assert_eq!(j1["reply"]["status"], "found");
    assert_eq!(j1["reply"]["replies"][0]["id"], "r-multi-1");
    assert_eq!(j1["directions"].as_array().unwrap().len(), 2);

    let c1 = run_query(
        &["message", "query", "--compact", bp, "m-multi-1"],
        &bad_tmp,
    );
    let c1_text = String::from_utf8(c1.stdout).unwrap();
    assert!(c1_text.contains("dispatcher → worker"), "{c1_text}");
    assert!(c1_text.contains("投递：投递未确认"), "{c1_text}");
    assert!(
        c1_text.contains("r-multi-1 (worker → dispatcher)"),
        "{c1_text}"
    );
    assert!(
        c1_text.contains("其他方向尝试：dispatcher → other"),
        "{c1_text}"
    );

    // 2. Same-direction explicit resend after unconfirmed preserves historical unconfirmed in JSON and compact.
    assert!(send_stdin(&fixture, bp, &m_worker).status.success());
    let q2 = run_query(&["message", "query", bp, "m-multi-1"], &bad_tmp);
    let j2: Value = serde_json::from_slice(&q2.stdout).unwrap();
    assert_eq!(j2["delivery"]["status"], "channel_accepted");
    assert_eq!(j2["delivery"]["had_unconfirmed"], true);
    assert_eq!(j2["delivery"]["receipts"].as_array().unwrap().len(), 2);
    assert_eq!(j2["delivery"]["receipts"][0]["delivery"], "unconfirmed");
    assert_eq!(
        j2["delivery"]["receipts"][1]["delivery"],
        "channel_accepted"
    );
    let c2 = run_query(
        &["message", "query", "--compact", bp, "m-multi-1"],
        &bad_tmp,
    );
    let c2_text = String::from_utf8(c2.stdout).unwrap();
    assert!(c2_text.contains("历史未确认"), "{c2_text}");

    // 3. Reverse bound direction reusing same ID reports multiple_directions without losing original R.
    let m_reverse = Message {
        id: "m-multi-1".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "reverse reuse".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert!(send_stdin(&fixture, bp, &m_reverse).status.success());
    let q3 = run_query(&["message", "query", bp, "m-multi-1"], &bad_tmp);
    let j3: Value = serde_json::from_slice(&q3.stdout).unwrap();
    assert!(j3["from"].is_null());
    assert!(j3["to"].is_null());
    assert_eq!(j3["delivery"]["status"], "multiple_directions");
    assert_eq!(j3["delivery"]["had_unconfirmed"], true);
    assert_eq!(j3["reply"]["status"], "ambiguous");
    assert_eq!(
        j3["directions"][0]["reply"]["replies"][0]["id"],
        "r-multi-1"
    );
    let c3 = run_query(
        &["message", "query", "--compact", bp, "m-multi-1"],
        &bad_tmp,
    );
    let c3_text = String::from_utf8(c3.stdout).unwrap();
    assert!(
        c3_text.contains("方向分组：dispatcher → worker"),
        "{c3_text}"
    );
    assert!(
        c3_text.contains("方向分组：worker → dispatcher"),
        "{c3_text}"
    );
}

#[test]
fn query_supports_dash_prefixed_message_ids_via_double_dash_terminator() {
    let fixture = Fixture::new();
    let (_, binding_path) = write_binding_json(&fixture, "binding-dash.json");
    let bp = binding_path.to_str().unwrap();
    let bad_tmp = fixture.dir.path().join("query-no-tmp");

    for id in ["-req-74", "--json"] {
        let msg = Message {
            id: id.into(),
            from: "dispatcher".into(),
            to: "worker".into(),
            from_host: None,
            to_host: None,
            from_session_ref: None,
            to_session_ref: None,
            reply_to: None,
            content: "dash-prefixed id".into(),
            handoff: None,
            reply_by: None,
            sla_hint: None,
        };
        assert!(send_stdin(&fixture, bp, &msg).status.success());
    }

    let q_req = run_query(&["message", "query", "--", bp, "-req-74"], &bad_tmp);
    assert!(
        q_req.status.success(),
        "{}",
        String::from_utf8_lossy(&q_req.stderr)
    );
    let j_req: Value = serde_json::from_slice(&q_req.stdout).unwrap();
    assert_eq!(j_req["message_id"], "-req-74");
    assert_eq!(j_req["delivery"]["status"], "channel_accepted");

    let q_json = run_query(
        &["message", "query", "--compact", "--", bp, "--json"],
        &bad_tmp,
    );
    assert!(
        q_json.status.success(),
        "{}",
        String::from_utf8_lossy(&q_json.stderr)
    );
    let text = String::from_utf8(q_json.stdout).unwrap();
    assert!(text.contains("消息 --json"), "{text}");

    let q_mid = run_query(&["message", "query", bp, "--", "-req-74"], &bad_tmp);
    assert!(
        q_mid.status.success(),
        "{}",
        String::from_utf8_lossy(&q_mid.stderr)
    );

    let extra = run_query(
        &[
            "message",
            "query",
            "--compact",
            "--",
            bp,
            "-req-74",
            "extra",
        ],
        &bad_tmp,
    );
    assert!(!extra.status.success());
}

struct PromptSpawnErrorTransport;
impl message::Transport for PromptSpawnErrorTransport {
    fn call(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        if args.get(1).map(String::as_str) == Some("prompt") {
            let mut missing = Command::new("/nonexistent/crewmoor-missing-prompt-bin");
            crewmoor::transport::output_piped(&mut missing, std::time::Duration::from_secs(1))?;
        }
        message::Native.call(config, args)
    }
}

#[test]
fn tui_prompt_spawn_error_records_rejected_before_submit_through_full_send_wrapper() {
    let fixture = Fixture::new();
    let (binding, binding_path) = write_binding_json(&fixture, "binding-spawn.json");
    let msg = Message {
        id: "req-spawn-74".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "prompt spawn fails before child starts".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let err =
        message::send_with_receipts(&binding_path, &binding, &msg, &PromptSpawnErrorTransport)
            .unwrap_err()
            .to_string();
    assert!(err.starts_with(message::SUBMISSION_UNCONFIRMED), "{err}");
    let report = message::query(&binding_path, &binding, "req-spawn-74").unwrap();
    assert_eq!(report.delivery.status, "rejected_before_submit");
    assert_eq!(
        report.delivery.failure_kind.as_deref(),
        Some("spawn_failed")
    );
}

struct AgyPostSubmitTransport {
    refuse_ticket: bool,
    ambiguous_reply: bool,
    prompt_seen: std::sync::atomic::AtomicBool,
    registry: std::path::PathBuf,
}
impl AgyPostSubmitTransport {
    fn is_post_submit_get(&self, args: &[String]) -> bool {
        self.prompt_seen.load(std::sync::atomic::Ordering::SeqCst)
            && !self.refuse_ticket
            && args.get(1).map(String::as_str) == Some("get")
    }
    fn handle_prompt(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        self.prompt_seen
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if self.refuse_ticket {
            mark_pending_tickets_refused(&self.registry);
        }
        let mut reply = message::Native.call(config, args)?;
        if self.ambiguous_reply {
            reply["agent"]["terminal_id"] = json!("term_changed");
        }
        Ok(reply)
    }
}
impl message::Transport for AgyPostSubmitTransport {
    fn claim_window(&self) -> std::time::Duration {
        std::time::Duration::from_millis(20)
    }
    fn call(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        if args.get(1).map(String::as_str) == Some("prompt") {
            return self.handle_prompt(config, args);
        }
        if self.is_post_submit_get(args) {
            return Err("simulated post-submit receiver identity failure".into());
        }
        message::Native.call(config, args)
    }
}

fn mark_pending_tickets_refused(registry: &Path) {
    let dir = registry.join(message::antigravity::TICKET_DIRECTORY);
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) == Some("pending") {
            fs::rename(&path, path.with_extension("refused")).unwrap();
        }
    }
}

fn agy_fixture() -> (Fixture, message::Binding, std::path::PathBuf) {
    let mut fixture = Fixture::new();
    let worker = super::register(
        fixture.dir.path(),
        "worker",
        crewmoor::config::AgentKind::Antigravity,
        Some("agy-conv-1"),
    );
    fixture.config.worker.instance = worker;
    fixture.agents =
        super::agents::Agents::spawn(fixture.dir.path(), &[("w1:p1", "codex"), ("w1:p2", "agy")]);
    fixture.state(&json!({
        "w1:p1": agent("codex", "codex-1", "w1:p1", "term_one"),
        "w1:p2": agent("agy", "agy-conv-1", "w1:p2", "term_two")
    }));
    let (binding, path) = write_binding_json(&fixture, "binding-agy-74.json");
    (fixture, binding, path)
}

#[test]
fn antigravity_post_submit_withdrawal_and_hook_refusal_record_unconfirmed() {
    let (fixture, binding, binding_path) = agy_fixture();
    let withdraw_transport = AgyPostSubmitTransport {
        refuse_ticket: false,
        ambiguous_reply: false,
        prompt_seen: std::sync::atomic::AtomicBool::new(false),
        registry: fixture.dir.path().to_path_buf(),
    };
    let msg_withdraw = Message {
        id: "agy-recheck-74".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "trigger succeeds then recheck withdraws".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let err =
        message::send_with_receipts(&binding_path, &binding, &msg_withdraw, &withdraw_transport)
            .unwrap_err()
            .to_string();
    assert!(err.contains("do not automatically resend"), "{err}");
    let rep_w = message::query(&binding_path, &binding, "agy-recheck-74").unwrap();
    assert_eq!(rep_w.delivery.status, "unconfirmed");
    assert_eq!(
        rep_w.delivery.failure_kind.as_deref(),
        Some("post_submit_withdrawn")
    );

    let refuse_transport = AgyPostSubmitTransport {
        refuse_ticket: true,
        ambiguous_reply: false,
        prompt_seen: std::sync::atomic::AtomicBool::new(false),
        registry: fixture.dir.path().to_path_buf(),
    };
    let msg_refuse = Message {
        id: "agy-refused-74".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "trigger succeeds then hook refuses".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let err_r =
        message::send_with_receipts(&binding_path, &binding, &msg_refuse, &refuse_transport)
            .unwrap_err()
            .to_string();
    assert!(
        err_r.contains("different instance or conversation"),
        "{err_r}"
    );
    let rep_r = message::query(&binding_path, &binding, "agy-refused-74").unwrap();
    assert_eq!(rep_r.delivery.status, "unconfirmed");
    assert_eq!(rep_r.delivery.failure_kind.as_deref(), Some("hook_refused"));

    // Ambiguous trigger reply (changed agent identity) while Hook wrote .refused also records unconfirmed.
    let ambig_transport = AgyPostSubmitTransport {
        refuse_ticket: true,
        ambiguous_reply: true,
        prompt_seen: std::sync::atomic::AtomicBool::new(false),
        registry: fixture.dir.path().to_path_buf(),
    };
    let msg_ambig = Message {
        id: "agy-ambig-refused-74".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "ambiguous trigger while hook refuses".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let err_a = message::send_with_receipts(&binding_path, &binding, &msg_ambig, &ambig_transport)
        .unwrap_err()
        .to_string();
    assert!(
        err_a.contains("different instance or conversation"),
        "{err_a}"
    );
    let rep_a = message::query(&binding_path, &binding, "agy-ambig-refused-74").unwrap();
    assert_eq!(rep_a.delivery.status, "unconfirmed");
    assert_eq!(rep_a.delivery.failure_kind.as_deref(), Some("hook_refused"));
}

#[derive(Clone, Copy)]
enum CoreSendFailure {
    Unavailable,
    Blocked,
    StatusMismatch,
    NotStarted,
    ConnectIo,
}

struct CoreMockTransport {
    cwd: std::path::PathBuf,
    disp_pid: u32,
    work_pid: u32,
    failure: CoreSendFailure,
}
impl CoreMockTransport {
    fn terminal_info(&self, handle: &str) -> Value {
        let pid = if handle == "t1" {
            self.disp_pid
        } else {
            self.work_pid
        };
        json!({
            "address": handle,
            "created_ms": 100u64,
            "pid": pid,
            "cwd": self.cwd,
            "argv": [super::agents::EXECUTABLE]
        })
    }
    fn send_error(&self) -> crewmoor::Result<Value> {
        match self.failure {
            CoreSendFailure::Unavailable => Err(crewmoor::failure::NativeFailure {
                code: "unavailable".into(),
                message: "save timed out; operation may have completed".into(),
            }
            .into()),
            CoreSendFailure::Blocked => Err(crewmoor::failure::NativeFailure {
                code: "blocked".into(),
                message: "waiting for approval".into(),
            }
            .into()),
            CoreSendFailure::StatusMismatch => Err(crewmoor::failure::NativeFailure {
                code: "status_mismatch".into(),
                message: "terminal status mismatch".into(),
            }
            .into()),
            CoreSendFailure::NotStarted => Err(message::NotStarted.into()),
            CoreSendFailure::ConnectIo => Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "connect failed before write",
            )
            .into()),
        }
    }
}
impl message::Transport for CoreMockTransport {
    fn remaining(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }
    fn call(&self, _config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        match args.first().map(String::as_str) {
            Some("server") => Ok(json!({"core": {"id": "core-74"}, "version": "0.1.23"})),
            Some("get") => Ok(self.terminal_info(&args[1])),
            Some("send") => self.send_error(),
            _ => Err("unexpected mock core call".into()),
        }
    }
}

fn core_binding_for_receipt_test(
    fixture: &mut Fixture,
) -> (message::Binding, std::path::PathBuf, u32, u32) {
    let procs = fixture.agents.processes();
    let disp_pid = procs["w1:p1"][0]["pid"].as_u64().unwrap() as u32;
    let work_pid = procs["w1:p2"][0]["pid"].as_u64().unwrap() as u32;
    fixture.config.runtime = crewmoor::config::Runtime::Core;
    fixture.config.host_spec = Some(crewmoor::host::spec::HostMessageConfig::HerdrCore {
        core_id: Some("core-74".into()),
        core_version: Some("0.1.23".into()),
    });
    fixture.config.dispatcher.handle = "t1".into();
    fixture.config.worker.handle = "t2".into();
    super::running_team::configure(&mut fixture.config, "message-test", "dispatcher", "worker");
    let init_transport = CoreMockTransport {
        cwd: fixture.dir.path().to_path_buf(),
        disp_pid,
        work_pid,
        failure: CoreSendFailure::Unavailable,
    };
    let config = serde_json::from_value(serde_json::to_value(&fixture.config).unwrap()).unwrap();
    let binding = message::Binding::bind(config, &init_transport).unwrap();
    let binding_path = fixture.dir.path().join("binding-core-74.json");
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    (binding, binding_path, disp_pid, work_pid)
}

#[test]
fn core_native_unavailable_records_unconfirmed_while_pre_write_refusals_record_rejected() {
    let mut fixture = Fixture::new();
    let (binding, binding_path, disp_pid, work_pid) = core_binding_for_receipt_test(&mut fixture);
    let cases = [
        (
            "core-unavail-74",
            CoreSendFailure::Unavailable,
            "save timed out",
            "unconfirmed",
            "timeout",
        ),
        (
            "core-blocked-74",
            CoreSendFailure::Blocked,
            "waiting for approval",
            "rejected_before_submit",
            "agent_blocked",
        ),
        (
            "core-mismatch-74",
            CoreSendFailure::StatusMismatch,
            "terminal status mismatch",
            "rejected_before_submit",
            "core_rejected",
        ),
        (
            "core-not-started-74",
            CoreSendFailure::NotStarted,
            "not started",
            "rejected_before_submit",
            "not_started",
        ),
        (
            "core-connect-io-74",
            CoreSendFailure::ConnectIo,
            "connect failed before write",
            "rejected_before_submit",
            "core_not_submitted",
        ),
    ];
    for (id, failure, expect_err, expect_status, expect_kind) in cases {
        let transport = CoreMockTransport {
            cwd: fixture.dir.path().to_path_buf(),
            disp_pid,
            work_pid,
            failure,
        };
        let msg = Message {
            id: id.into(),
            from: "dispatcher".into(),
            to: "worker".into(),
            from_host: None,
            to_host: None,
            from_session_ref: None,
            to_session_ref: None,
            reply_to: None,
            content: "core phase classification test".into(),
            handoff: None,
            reply_by: None,
            sla_hint: None,
        };
        let err = message::send_with_receipts(&binding_path, &binding, &msg, &transport)
            .unwrap_err()
            .to_string();
        assert!(err.contains(expect_err), "{id}: {err}");
        let report = message::query(&binding_path, &binding, id).unwrap();
        assert_eq!(report.delivery.status, expect_status, "{id}");
        assert_eq!(
            report.delivery.failure_kind.as_deref(),
            Some(expect_kind),
            "{id}"
        );
    }
}

fn rename_pending_tickets(registry: &Path, ext: &str) {
    let dir = registry.join(message::antigravity::TICKET_DIRECTORY);
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) == Some("pending") {
            fs::rename(&path, path.with_extension(ext)).unwrap();
        }
    }
}

struct CoreAgyTransport {
    cwd: std::path::PathBuf,
    registry: std::path::PathBuf,
    disp_pid: u32,
    work_pid: u32,
    failure: CoreSendFailure,
    ticket_ext: Option<&'static str>,
}
impl CoreAgyTransport {
    fn terminal_info(&self, handle: &str) -> Value {
        let pid = if handle == "t1" {
            self.disp_pid
        } else {
            self.work_pid
        };
        json!({
            "address": handle,
            "created_ms": 100u64,
            "pid": pid,
            "cwd": self.cwd,
            "argv": [super::agents::EXECUTABLE],
            "reported": true,
            "status": {"state": "working"}
        })
    }
    fn handle_send(&self) -> crewmoor::Result<Value> {
        if let Some(ext) = self.ticket_ext {
            rename_pending_tickets(&self.registry, ext);
        }
        let inner = CoreMockTransport {
            cwd: self.cwd.clone(),
            disp_pid: self.disp_pid,
            work_pid: self.work_pid,
            failure: self.failure,
        };
        inner.send_error()
    }
}
impl message::Transport for CoreAgyTransport {
    fn remaining(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }
    fn claim_window(&self) -> std::time::Duration {
        std::time::Duration::from_millis(20)
    }
    fn call(&self, _config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        match args.first().map(String::as_str) {
            Some("server") => Ok(json!({"core": {"id": "core-74"}, "version": "0.1.23"})),
            Some("get") => Ok(self.terminal_info(&args[1])),
            Some("send") => self.handle_send(),
            _ => Err("unexpected mock core-agy call".into()),
        }
    }
}

fn core_agy_binding_for_test() -> (Fixture, message::Binding, std::path::PathBuf, u32, u32) {
    let mut fixture = Fixture::new();
    let worker = super::register(
        fixture.dir.path(),
        "worker",
        crewmoor::config::AgentKind::Antigravity,
        Some("core-agy-conv-1"),
    );
    fixture.config.worker.instance = worker;
    fixture.agents =
        super::agents::Agents::spawn(fixture.dir.path(), &[("w1:p1", "codex"), ("w1:p2", "agy")]);
    let (binding, binding_path, disp_pid, work_pid) = core_binding_for_receipt_test(&mut fixture);
    (fixture, binding, binding_path, disp_pid, work_pid)
}

#[test]
fn core_antigravity_unavailable_keeps_unconfirmed_for_pending_refused_and_accepts_injected() {
    let (fixture, binding, binding_path, disp_pid, work_pid) = core_agy_binding_for_test();
    let base_msg = |id: &str| Message {
        id: id.into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "core antigravity unavailable classification".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let make_transport = |failure, ticket_ext| CoreAgyTransport {
        cwd: fixture.dir.path().to_path_buf(),
        registry: fixture.dir.path().to_path_buf(),
        disp_pid,
        work_pid,
        failure,
        ticket_ext,
    };

    // (a) unavailable + ticket still .pending -> unconfirmed (not revoked as pre-write refusal).
    let t_pending = make_transport(CoreSendFailure::Unavailable, None);
    let err_p = message::send_with_receipts(
        &binding_path,
        &binding,
        &base_msg("core-agy-unavail-pending"),
        &t_pending,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err_p.starts_with(message::SUBMISSION_UNCONFIRMED),
        "{err_p}"
    );
    let rep_p = message::query(&binding_path, &binding, "core-agy-unavail-pending").unwrap();
    assert_eq!(rep_p.delivery.status, "unconfirmed");
    assert_eq!(rep_p.delivery.failure_kind.as_deref(), Some("timeout"));

    // (b) unavailable + Hook wrote .refused -> unconfirmed (hook_refused).
    let t_refused = make_transport(CoreSendFailure::Unavailable, Some("refused"));
    let err_r = message::send_with_receipts(
        &binding_path,
        &binding,
        &base_msg("core-agy-unavail-refused"),
        &t_refused,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err_r.contains("different instance or conversation"),
        "{err_r}"
    );
    let rep_r = message::query(&binding_path, &binding, "core-agy-unavail-refused").unwrap();
    assert_eq!(rep_r.delivery.status, "unconfirmed");
    assert_eq!(rep_r.delivery.failure_kind.as_deref(), Some("hook_refused"));

    // (c) unavailable + Hook wrote .injected -> channel_accepted (hook-injected).
    let t_injected = make_transport(CoreSendFailure::Unavailable, Some("injected"));
    let msg_injected = base_msg("core-agy-unavail-injected");
    let ok_receipt =
        message::send_with_receipts(&binding_path, &binding, &msg_injected, &t_injected).unwrap();
    assert_eq!(ok_receipt.transport, "hook-injected");
    let rep_i = message::query(&binding_path, &binding, "core-agy-unavail-injected").unwrap();
    assert_eq!(rep_i.delivery.status, "channel_accepted");
    assert_eq!(rep_i.delivery.transport.as_deref(), Some("hook-injected"));

    // (d) Controls: proven pre-write refusals (blocked, status_mismatch) stay rejected_before_submit.
    for (id, failure) in [
        ("core-agy-blocked", CoreSendFailure::Blocked),
        ("core-agy-mismatch", CoreSendFailure::StatusMismatch),
    ] {
        let t_ref = make_transport(failure, None);
        assert!(
            message::send_with_receipts(&binding_path, &binding, &base_msg(id), &t_ref).is_err()
        );
        let rep = message::query(&binding_path, &binding, id).unwrap();
        assert_eq!(rep.delivery.status, "rejected_before_submit", "{id}");
    }
}
