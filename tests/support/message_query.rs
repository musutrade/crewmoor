//! Integration tests for Issue #74: per-binding receipt persistence and read-only message query.
use super::{Fixture, agent, dir_entries, request, run_send_cli_stdin, write_binding_json};
use crewmoor::{
    feedback,
    message::{self, Message},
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
        reply_to: None,
        content: "SECRET_BODY_MARKER_74 must never enter receipt log".into(),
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
        reply_to: None,
        content: "dispatch under flaky connection".into(),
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
        reply_to: Some("req-74-unc".into()),
        content: "received original and replied".into(),
    };
    assert!(send_stdin(&fixture, bp, &good_reply).status.success());

    // 4. Foreign team with identical message ID must never leak in (even if written to same log).
    inject_foreign_team_reply(&binding_path, "req-74-unc");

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
        reply_to: None,
        content: "unrelated worker status".into(),
    };
    assert!(send_stdin(fixture, bp, &unrelated).status.success());

    let other_id = Message {
        id: "worker-other-reply".into(),
        from: "worker".into(),
        to: "dispatcher".into(),
        reply_to: Some("some-other-req".into()),
        content: "reply to another request".into(),
    };
    assert!(send_stdin(fixture, bp, &other_id).status.success());

    let wrong_dir = Message {
        id: "disp-wrong-dir".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        reply_to: Some("req-74-unc".into()),
        content: "same sender cannot count as recipient reply".into(),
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
        reply_to: Some("req-74-unc".into()),
        content: "blocked reply".into(),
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
        reply_to: None,
        content: "same id in another binding".into(),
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
        reply_to: Some(message_id.into()),
        content: "foreign reply".into(),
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
        reply_to: None,
        content: "should reject before submit".into(),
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
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"unconfirmed\",\"transport\":\"accepted\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"t\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"reply_to\":\"m1\",\"delivery\":\"unconfirmed\"}\n",
        b"{\"recorded_ms\":1,\"team\":\"\",\"dispatcher_instance\":\"d\",\"worker_instance\":\"w\",\"id\":\"m1\",\"from\":\"dispatcher\",\"to\":\"worker\",\"delivery\":\"unconfirmed\"}\n",
    ];
    for line in bad_lines {
        let mut data = orig_bytes.to_vec();
        data.extend_from_slice(line);
        fs::write(log_path, &data).unwrap();
        let out = run_query(&["message", "query", bp, "request-9-1"], bad_tmp);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("at line 2"));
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
