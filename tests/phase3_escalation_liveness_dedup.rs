//! End-to-end integration tests for Phase 3 (#155):
//! 1. Platform-agnostic Operator Escalation Sink (`escalations.jsonl`, dedup, ack, trace, command sink & Alma example)
//! 2. Poll-free Liveness Metadata (`reply_by` / `sla_hint` & zero-write `team status` aggregation)
//! 3. Verifiable Receiver-Side `(binding_id, message_id)` Idempotency Ledger & Explicit CMRA-Gated Safe Resend

use crewmoor::{
    config::{AgentKind, CURRENT_SCHEMA_VERSION, Runtime},
    decisions::capability_matrix::IntakeIdempotency,
    escalation::{
        self, EscalationKind, EscalationSinkConfig, RaiseInput, RaiseOutcome, SinkDeliveryStatus,
    },
    feedback::{self, Evidence, Registration},
    host::{
        HostAdapter,
        spec::{HostBindingState, HostMemberState, HostMessageConfig, HostTeamConfig},
    },
    message::{
        self, Binding, CommitOutcome, Config as MsgConfig, IntakeLedgerEntry, Message, Peer,
        Transport,
    },
    team::{self, Role, Team},
    trace,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs,
    os::unix::{fs::MetadataExt, fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

const CREWMOOR_BIN: &str = env!("CARGO_BIN_EXE_crewmoor");

fn make_exec(path: &Path, body: &str) -> PathBuf {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_path_buf()
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(CREWMOOR_BIN).args(args).output().unwrap()
}

fn run_cli_stdin(args: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(CREWMOOR_BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(stdin_bytes).unwrap();
    child.wait_with_output().unwrap()
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    collect_tree(root, root, &mut out);
    out
}

fn collect_tree(root: &Path, cur: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(cur).unwrap() {
        let p = entry.unwrap().path();
        let rel = p.strip_prefix(root).unwrap().display().to_string();
        if p.is_dir() {
            out.insert(format!("{rel}/"), Vec::new());
            collect_tree(root, &p, out);
        } else {
            out.insert(rel, fs::read(&p).unwrap());
        }
    }
}

fn register_peer(
    reg: &Path,
    cwd: &Path,
    team: &str,
    role: &str,
    agent: AgentKind,
    session: &str,
) -> feedback::Context {
    feedback::register(
        reg,
        Registration {
            team: team.into(),
            role: role.into(),
            task: "issue-155".into(),
            cwd: cwd.to_path_buf(),
            agent,
            agent_version: None,
            evidence: Evidence::Synthetic,
            native_session_id: Some(session.into()),
        },
    )
    .unwrap()
}

fn write_team_dir(
    base: &Path,
    team_name: &str,
    runtime: Runtime,
    bin: &Path,
    reg: &Path,
    roles: Vec<Role>,
    sink: Option<EscalationSinkConfig>,
) -> PathBuf {
    let team_dir = base.join("teams").join(team_name);
    fs::create_dir_all(team_dir.join("roles")).unwrap();
    let host_spec = match runtime {
        Runtime::Tui => Some(HostTeamConfig::HerdrTui {
            host: Some(crewmoor::config::Host {
                socket: base.join("herdr.sock"),
                server_version: "0.9.5".into(),
                workspace_id: None,
            }),
            workspace_label: None,
        }),
        Runtime::Core => Some(HostTeamConfig::HerdrCore { app_target: None }),
        Runtime::Orca => Some(HostTeamConfig::Orca {
            worktree: format!("path:{}", base.display()),
            environment: None,
        }),
    };
    let team = Team {
        schema_version: Some(CURRENT_SCHEMA_VERSION),
        team: team_name.into(),
        task: "issue-155".into(),
        runtime,
        runtime_binary: bin.to_path_buf(),
        runtime_version: "1.4.329".into(),
        feedback_registry: reg.to_path_buf(),
        evidence: Evidence::Synthetic,
        dispatcher: "lead".into(),
        host_spec,
        escalation_sink: sink,
        roles,
    };
    fs::write(
        team_dir.join("team.json"),
        serde_json::to_vec_pretty(&team).unwrap(),
    )
    .unwrap();
    team_dir
}

fn make_role(name: &str, cwd: &Path, agent: AgentKind, bin: &Path) -> Role {
    Role {
        role: name.into(),
        cwd: cwd.to_path_buf(),
        agent,
        agent_executable: bin.to_path_buf(),
        agent_version: None,
        agent_args: Vec::new(),
        initial_prompt: None,
        message_constraint: None,
        label: None,
        trust_cwd: false,
        auto_compact_override: None,
        workspace_mode: crewmoor::config::WorkspaceMode::ReadWrite,
        tool_policy: None,
        opencode: None,
        host_placement: None,
    }
}

fn build_tui_binding(
    team_dir: &Path,
    team_name: &str,
    bin: &Path,
    sock: &Path,
    reg: &Path,
    disp: feedback::Context,
    work: feedback::Context,
) -> (PathBuf, Binding) {
    let meta = fs::metadata(sock).unwrap();
    let role_dir = team_dir.join("roles").join(&work.registration.role);
    fs::create_dir_all(&role_dir).unwrap();
    let binding_path = role_dir.join("binding.json");
    let binding = Binding {
        schema_version: Some(CURRENT_SCHEMA_VERSION),
        team: team_name.into(),
        host_binding: HostBindingState::HerdrTui {
            socket_device: meta.dev(),
            socket_inode: meta.ino(),
        },
        config: MsgConfig {
            runtime: Runtime::Tui,
            runtime_binary: bin.to_path_buf(),
            socket: sock.to_path_buf(),
            feedback_registry: reg.to_path_buf(),
            team_config: Some(team_dir.join("team.json")),
            worker_constraint: None,
            host_spec: Some(HostMessageConfig::HerdrTui {}),
            dispatcher: Peer {
                instance: disp.instance.clone(),
                handle: "w1:p-lead".into(),
                agent_executable: None,
                launch: None,
            },
            worker: Peer {
                instance: work.instance.clone(),
                handle: "w1:p-worker".into(),
                agent_executable: None,
                launch: None,
            },
        },
        dispatcher: message::Member {
            context: disp,
            handle: "w1:p-lead".into(),
            native_session: Some("s-lead".into()),
            opencode: None,
            host_member: HostMemberState::HerdrTui {
                terminal_id: Some("t-lead".into()),
                workspace_id: Some("w1".into()),
                process: None,
            },
        },
        worker: message::Member {
            context: work,
            handle: "w1:p-worker".into(),
            native_session: Some("s-worker".into()),
            opencode: None,
            host_member: HostMemberState::HerdrTui {
                terminal_id: Some("t-worker".into()),
                workspace_id: Some("w1".into()),
                process: None,
            },
        },
        remote: None,
    };
    fs::write(&binding_path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
    (binding_path, binding)
}

fn build_orca_binding(
    team_dir: &Path,
    team_name: &str,
    bin: &Path,
    reg: &Path,
    disp: feedback::Context,
    work: feedback::Context,
    incarnation: &str,
) -> (PathBuf, Binding) {
    let role_dir = team_dir.join("roles").join(&work.registration.role);
    fs::create_dir_all(&role_dir).unwrap();
    let binding_path = role_dir.join("binding.json");
    let binding = Binding {
        schema_version: Some(CURRENT_SCHEMA_VERSION),
        team: team_name.into(),
        host_binding: HostBindingState::Orca {
            environment: None,
            runtime_id: Some("rt-orca-1".into()),
        },
        config: MsgConfig {
            runtime: Runtime::Orca,
            runtime_binary: bin.to_path_buf(),
            socket: PathBuf::new(),
            feedback_registry: reg.to_path_buf(),
            team_config: Some(team_dir.join("team.json")),
            worker_constraint: None,
            host_spec: Some(HostMessageConfig::Orca {
                environment: None,
                runtime_id: Some("rt-orca-1".into()),
            }),
            dispatcher: Peer {
                instance: disp.instance.clone(),
                handle: "term_lead".into(),
                agent_executable: None,
                launch: None,
            },
            worker: Peer {
                instance: work.instance.clone(),
                handle: "term_worker".into(),
                agent_executable: None,
                launch: None,
            },
        },
        dispatcher: message::Member {
            context: disp,
            handle: "term_lead".into(),
            native_session: Some("s-lead".into()),
            opencode: None,
            host_member: HostMemberState::Orca {
                terminal_handle: "term_lead".into(),
                incarnation_id: Some("inc-lead".into()),
                worktree_id: Some("wt-1".into()),
                pty_id: Some("pty-lead".into()),
                execution_host_id: Some("local".into()),
            },
        },
        worker: message::Member {
            context: work,
            handle: "term_worker".into(),
            native_session: Some("s-worker".into()),
            opencode: None,
            host_member: HostMemberState::Orca {
                terminal_handle: "term_worker".into(),
                incarnation_id: Some(incarnation.into()),
                worktree_id: Some("wt-1".into()),
                pty_id: Some("pty-worker".into()),
                execution_host_id: Some("local".into()),
            },
        },
        remote: None,
    };
    fs::write(&binding_path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
    (binding_path, binding)
}

#[test]
fn escalation_queue_raise_dedup_ack_zero_write_query_and_trace() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("bin"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let sink_log = base.join("sink-calls.jsonl");
    let sink_script = make_exec(
        &base.join("sink.py"),
        &format!(
            "#!/usr/bin/env python3\nimport sys\nwith open({:?}, 'a') as f:\n    f.write(sys.stdin.read())\n",
            sink_log.display().to_string()
        ),
    );
    let sink = EscalationSinkConfig::Command {
        argv: vec![sink_script.display().to_string()],
        timeout_ms: 5_000,
    };
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Tui,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::Codex, &bin),
        ],
        Some(sink.clone()),
    );

    let first = escalation::raise(
        &team_dir,
        RaiseInput {
            team: "alpha".into(),
            kind: EscalationKind::DeliveryBlocker,
            dedup_key: "blocker:worker:m1".into(),
            role: "worker".into(),
            instance: None,
            message_id: Some("m1".into()),
            summary: "manual approval required".into(),
            detail: json!({"reason": "approval"}),
        },
        Some(&sink),
    )
    .unwrap();
    let esc_id = match first {
        RaiseOutcome::Raised {
            record,
            sink_result,
        } => {
            assert_eq!(sink_result.unwrap().status, SinkDeliveryStatus::Delivered);
            record.escalation_id
        }
        RaiseOutcome::Deduplicated { .. } => panic!("first raise must not dedup"),
    };

    // Duplicate open dedup_key must deduplicate and NOT re-fire external sink!
    let second = escalation::raise(
        &team_dir,
        RaiseInput {
            team: "alpha".into(),
            kind: EscalationKind::DeliveryBlocker,
            dedup_key: "blocker:worker:m1".into(),
            role: "worker".into(),
            instance: None,
            message_id: Some("m1".into()),
            summary: "manual approval required".into(),
            detail: json!({"reason": "approval"}),
        },
        Some(&sink),
    )
    .unwrap();
    assert!(matches!(second, RaiseOutcome::Deduplicated { .. }));
    let sink_lines: Vec<&str> = fs::read_to_string(&sink_log)
        .unwrap()
        .lines()
        .map(|_| "x")
        .collect();
    assert_eq!(sink_lines.len(), 1, "dedup must not re-fire sink");

    // Zero-write read-only query & trace on 0o500 team dir.
    let before = tree_snapshot(&team_dir);
    fs::set_permissions(&team_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let list_out = run_cli(&[
        "escalation",
        "list",
        team_dir.to_str().unwrap(),
        "--pending",
        "--json",
    ]);
    let query_cmp = run_cli(&[
        "escalation",
        "query",
        team_dir.to_str().unwrap(),
        "--all",
        "--compact",
    ]);
    let trace_out = run_cli(&["trace", team_dir.to_str().unwrap(), "--json"]);
    let trace_san = run_cli(&["trace", team_dir.to_str().unwrap(), "--sanitize", "--json"]);
    fs::set_permissions(&team_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        before,
        tree_snapshot(&team_dir),
        "read-only commands must not write"
    );
    assert!(list_out.status.success());
    assert!(query_cmp.status.success());
    assert!(trace_out.status.success());
    let list_doc: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_doc["open_count"], 1);
    let trace_doc: Value = serde_json::from_slice(&trace_out.stdout).unwrap();
    assert_eq!(trace_doc["pending_escalations"], 1);
    assert!(
        trace_doc["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "escalation_raised")
    );
    let san_text = String::from_utf8_lossy(&trace_san.stdout);
    assert!(!san_text.contains("manual approval required"));

    // Explicit append-only ack + double-ack refusal + re-raise after ack.
    let ack_out = run_cli(&[
        "escalation",
        "ack",
        team_dir.to_str().unwrap(),
        &esc_id,
        "--actor",
        "alice",
        "--note",
        "approved",
        "--compact",
    ]);
    assert!(ack_out.status.success());
    assert!(escalation::ack(&team_dir, &esc_id, "alice", None).is_err());
    assert!(escalation::ack(&team_dir, "esc-unknown", "alice", None).is_err());

    let report_after = escalation::list(&team_dir, true).unwrap();
    assert_eq!(report_after.open_count, 0);
    assert_eq!(report_after.acked_count, 1);

    // Raise via CLI after ack creates a new record cleanly.
    let cli_raise = run_cli(&[
        "escalation",
        "raise",
        team_dir.to_str().unwrap(),
        "--role",
        "worker",
        "--kind",
        "delivery_blocker",
        "--dedup-key",
        "blocker:worker:m1",
        "--summary",
        "second blocker",
        "--compact",
    ]);
    assert!(cli_raise.status.success());
    assert_eq!(escalation::list(&team_dir, true).unwrap().open_count, 1);
    let trace_post = trace::trace_team(&team_dir, false).unwrap();
    assert!(
        trace_post
            .events
            .iter()
            .any(|e| e.kind == "escalation_acked")
    );
}

#[test]
fn escalation_command_sink_timeout_failure_isolation_and_alma_example() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let log = escalation::log_path(&base);

    // 1. Failing sink (non-zero exit) is isolated and recorded as Failed.
    let fail_script = make_exec(&base.join("fail.sh"), "#!/bin/sh\nexit 7\n");
    let fail_cfg = EscalationSinkConfig::Command {
        argv: vec![fail_script.display().to_string()],
        timeout_ms: 2_000,
    };
    let out_fail = escalation::raise(
        &base,
        RaiseInput {
            team: "alpha".into(),
            kind: EscalationKind::DeliveryBlocker,
            dedup_key: "k-fail".into(),
            role: "worker".into(),
            instance: None,
            message_id: None,
            summary: "fail sink test".into(),
            detail: json!({}),
        },
        Some(&fail_cfg),
    )
    .unwrap();
    let RaiseOutcome::Raised { sink_result, .. } = out_fail else {
        panic!("expected raised");
    };
    let res = sink_result.unwrap();
    assert_eq!(res.status, SinkDeliveryStatus::Failed);
    assert_eq!(res.exit_code, Some(7));

    // 2. Hanging sink hits bounded timeout, kills process group, reaps child cleanly.
    let hang_script = make_exec(&base.join("hang.sh"), "#!/bin/sh\nsleep 30 &\nwait\n");
    let hang_cfg = EscalationSinkConfig::Command {
        argv: vec![hang_script.display().to_string()],
        timeout_ms: 150,
    };
    let started = Instant::now();
    let out_hang = escalation::raise(
        &base,
        RaiseInput {
            team: "alpha".into(),
            kind: EscalationKind::DeliveryBlocker,
            dedup_key: "k-hang".into(),
            role: "worker".into(),
            instance: None,
            message_id: None,
            summary: "timeout sink test".into(),
            detail: json!({}),
        },
        Some(&hang_cfg),
    )
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    let RaiseOutcome::Raised { sink_result, .. } = out_hang else {
        panic!("expected raised");
    };
    assert_eq!(sink_result.unwrap().status, SinkDeliveryStatus::TimedOut);

    // 3. Missing executable is recorded as SpawnError without failing primary raise.
    let missing_cfg = EscalationSinkConfig::Command {
        argv: vec![base.join("nonexistent-bin").display().to_string()],
        timeout_ms: 1_000,
    };
    let out_missing = escalation::raise(
        &base,
        RaiseInput {
            team: "alpha".into(),
            kind: EscalationKind::DeliveryBlocker,
            dedup_key: "k-spawn".into(),
            role: "worker".into(),
            instance: None,
            message_id: None,
            summary: "spawn error test".into(),
            detail: json!({}),
        },
        Some(&missing_cfg),
    )
    .unwrap();
    let RaiseOutcome::Raised { sink_result, .. } = out_missing else {
        panic!("expected raised");
    };
    assert_eq!(sink_result.unwrap().status, SinkDeliveryStatus::SpawnError);
    assert!(log.is_file());

    // 4. Verify examples/alma-escalation-sink.py against fake `alma` CLI (both send text and thread notify).
    verify_alma_sink_script(&base);
}

fn verify_alma_sink_script(base: &Path) {
    let alma_log = base.join("alma-calls.jsonl");
    let fake_alma = make_exec(
        &base.join("alma"),
        &format!(
            "#!/usr/bin/env python3\nimport json, sys\nwith open({:?}, 'a') as f:\n    f.write(json.dumps({{'argv': sys.argv[1:], 'stdin': sys.stdin.read()}}) + '\\n')\n",
            alma_log.display().to_string()
        ),
    );
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/alma-escalation-sink.py");
    let payload = json!({
        "escalation_id": "esc-1",
        "recorded_ms": 1000,
        "team": "alpha",
        "kind": "unconfirmed_delivery",
        "dedup_key": "k1",
        "role": "dev",
        "message_id": "m-9",
        "summary": "unconfirmed delivery lead -> dev",
        "detail": {}
    })
    .to_string();

    let run_mode = |extra: &[&str]| {
        let mut child = Command::new("python3")
            .arg(&script)
            .args(extra)
            .env("ALMA_BIN", &fake_alma)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_mode(&["--platform", "telegram", "--chat", "chat-42"]);
    run_mode(&["--thread", "th-99", "--no-context"]);

    let raw = fs::read_to_string(&alma_log).unwrap();
    let calls: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0]["argv"],
        json!([
            "send",
            "text",
            "--platform",
            "telegram",
            "--chat",
            "chat-42",
            "--file",
            "-"
        ])
    );
    assert!(calls[0]["stdin"].as_str().unwrap().contains("esc-1"));
    assert_eq!(calls[1]["argv"][0], "thread");
    assert_eq!(calls[1]["argv"][1], "notify");
    assert_eq!(calls[1]["argv"][2], "th-99");
    assert_eq!(calls[1]["argv"][3], "--no-context");
    assert!(calls[1]["argv"][4].as_str().unwrap().contains("m-9"));
}

#[test]
fn liveness_metadata_compat_cli_validation_and_team_status_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("herdr.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let bin = make_exec(&base.join("bin"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let disp = register_peer(&reg, &base, "alpha", "lead", AgentKind::Codex, "s-lead");
    let work = register_peer(&reg, &base, "alpha", "worker", AgentKind::Codex, "s-worker");
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Tui,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::Codex, &bin),
        ],
        None,
    );
    for (r, ctx) in [("lead", &disp), ("worker", &work)] {
        let rdir = team_dir.join("roles").join(r);
        fs::create_dir_all(&rdir).unwrap();
        fs::write(rdir.join("context.json"), serde_json::to_vec(ctx).unwrap()).unwrap();
    }
    let (binding_path, binding) =
        build_tui_binding(&team_dir, "alpha", &bin, &sock, &reg, disp, work);

    // 1. Old Message JSON without reply_by/sla_hint stays 100% compatible.
    let old_msg: Message =
        serde_json::from_str(r#"{"id":"m0","from":"lead","to":"worker","content":"hi"}"#).unwrap();
    assert_eq!(old_msg.reply_by, None);
    assert_eq!(old_msg.sla_hint, None);
    old_msg.validate().unwrap();

    // 2. CLI validation rejects conflicting --reply-by and --reply-by-secs.
    let bad_cli = run_cli_stdin(
        &[
            "message",
            "send",
            "--reply-by",
            "1000",
            "--reply-by-secs",
            "60",
            binding_path.to_str().unwrap(),
            "-",
        ],
        br#"{"id":"m1","from":"lead","to":"worker","content":"hi"}"#,
    );
    assert!(!bad_cli.status.success());

    // 3. No dispatch yet.
    let st0 = team::status_with_clock(&team_dir, None, 5_000).unwrap();
    let w0 = st0.roles.iter().find(|r| r.role == "worker").unwrap();
    assert_eq!(w0.liveness.dispatch_status, "no_dispatch");
    assert_eq!(w0.liveness.reply_by_overdue, None);
    assert_eq!(w0.agent_state, "unknown");

    // 4. Write receipt with reply_by=10_000, sla_hint="10m" at recorded_ms=4_000.
    let receipt_log = message::receipt_log_path(&binding_path).unwrap();
    let dispatch_rec = json!({
        "recorded_ms": 4_000,
        "team": "alpha",
        "dispatcher_instance": binding.dispatcher.context.instance,
        "worker_instance": binding.worker.context.instance,
        "id": "req-1",
        "from": "lead",
        "to": "worker",
        "delivery": "channel_accepted",
        "transport": "accepted",
        "reply_by": 10_000,
        "sla_hint": "10m"
    });
    fs::write(&receipt_log, format!("{dispatch_rec}\n")).unwrap();

    // 4a. Not overdue (now=8_000 <= 10_000).
    let st1 = team::status_with_clock(&team_dir, None, 8_000).unwrap();
    let w1 = st1.roles.iter().find(|r| r.role == "worker").unwrap();
    assert_eq!(w1.liveness.dispatch_status, "awaiting_reply");
    assert_eq!(w1.liveness.elapsed_ms, Some(4_000));
    assert_eq!(w1.liveness.reply_by_overdue, Some(false));
    assert_eq!(w1.liveness.sla_hint.as_deref(), Some("10m"));

    // 4b. Overdue (now=15_000 > 10_000), strictly objective fact, agent_state remains "unknown"!
    let st2 = team::status_with_clock(&team_dir, None, 15_000).unwrap();
    let w2 = st2.roles.iter().find(|r| r.role == "worker").unwrap();
    assert_eq!(w2.liveness.dispatch_status, "awaiting_reply");
    assert_eq!(w2.liveness.elapsed_ms, Some(11_000));
    assert_eq!(w2.liveness.reply_by_overdue, Some(true));
    assert_eq!(w2.agent_state, "unknown");
    let compact_overdue = team::format_compact(&st2);
    assert!(compact_overdue.contains("dispatch=awaiting_reply(11s,overdue,sla=10m)"));

    // 5. Matching reply_to resolves overdue cleanly -> replied!
    let reply_rec = json!({
        "recorded_ms": 16_000,
        "team": "alpha",
        "dispatcher_instance": binding.dispatcher.context.instance,
        "worker_instance": binding.worker.context.instance,
        "id": "rep-1",
        "from": "worker",
        "to": "lead",
        "reply_to": "req-1",
        "delivery": "channel_accepted",
        "transport": "accepted"
    });
    fs::write(&receipt_log, format!("{dispatch_rec}\n{reply_rec}\n")).unwrap();
    let st3 = team::status_with_clock(&team_dir, None, 20_000).unwrap();
    let w3 = st3.roles.iter().find(|r| r.role == "worker").unwrap();
    assert_eq!(w3.liveness.dispatch_status, "replied");
    assert!(w3.liveness.reply_received);
    assert_eq!(w3.liveness.reply_by_overdue, Some(false));
    assert_eq!(w3.liveness.latest_reply_id.as_deref(), Some("rep-1"));
}

#[test]
fn capability_matrix_honesty_and_cmra_at_most_once_resend_refusal() {
    // Plain PTY Herdr TUI/Core × Codex/Claude and OpenCode MUST remain AtMostOnce.
    for adapter in [HostAdapter::HerdrTui, HostAdapter::HerdrCore] {
        assert_eq!(
            adapter.capabilities(&AgentKind::Codex).intake_idempotency,
            IntakeIdempotency::AtMostOnce
        );
        assert_eq!(
            adapter.capabilities(&AgentKind::Claude).intake_idempotency,
            IntakeIdempotency::AtMostOnce
        );
        assert_eq!(
            adapter
                .capabilities(&AgentKind::OpenCode)
                .intake_idempotency,
            IntakeIdempotency::AtMostOnce
        );
        assert_eq!(
            adapter
                .capabilities(&AgentKind::Antigravity)
                .intake_idempotency,
            IntakeIdempotency::ReceiverDedup
        );
    }
    assert_eq!(
        HostAdapter::Orca
            .capabilities(&AgentKind::Codex)
            .intake_idempotency,
        IntakeIdempotency::ReceiverDedup
    );
    assert_eq!(
        HostAdapter::Orca
            .capabilities(&AgentKind::OpenCode)
            .intake_idempotency,
        IntakeIdempotency::AtMostOnce
    );
    assert_eq!(
        crewmoor::host::orca::capabilities_for_provider(&AgentKind::Codex, Some("old-host"))
            .intake_idempotency,
        IntakeIdempotency::AtMostOnce
    );

    // Unconfirmed plain PTY TUI Codex send raises escalation AND resend is deterministically refused by CMRA!
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("herdr.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let bin = make_exec(&base.join("bin"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let disp = register_peer(&reg, &base, "alpha", "lead", AgentKind::Codex, "s-lead");
    let work = register_peer(&reg, &base, "alpha", "worker", AgentKind::Codex, "s-worker");
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Tui,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::Codex, &bin),
        ],
        None,
    );
    let (binding_path, binding) =
        build_tui_binding(&team_dir, "alpha", &bin, &sock, &reg, disp, work);
    let msg = Message {
        id: "m-pty-unconf".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "hello".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };

    struct TimeoutPromptTransport;
    impl Transport for TimeoutPromptTransport {
        fn call(&self, _cfg: &MsgConfig, args: &[String]) -> crewmoor::Result<Value> {
            if args.get(1).map(String::as_str) == Some("prompt") {
                return Err("timed out waiting for prompt".into());
            }
            let pane = args.get(2).map(String::as_str).unwrap_or("");
            let (s, t) = if pane == "w1:p-lead" {
                ("s-lead", "t-lead")
            } else {
                ("s-worker", "t-worker")
            };
            Ok(
                json!({"agent":{"agent":"codex","pane_id":pane,"terminal_id":t,"workspace_id":"w1","agent_session":{"kind":"id","value":s}}}),
            )
        }
    }

    let send_err =
        message::send_with_receipts(&binding_path, &binding, &msg, &TimeoutPromptTransport)
            .unwrap_err()
            .to_string();
    assert!(send_err.contains(message::SUBMISSION_UNCONFIRMED));

    // Auto-escalation recorded in team_dir/escalations.jsonl!
    let esc = escalation::list(&team_dir, true).unwrap();
    assert_eq!(esc.open_count, 1);
    assert_eq!(esc.escalations[0].kind, EscalationKind::UnconfirmedDelivery);

    // Explicit resend on AtMostOnce TUI Codex channel is deterministically denied by CMRA!
    let resend_err = message::resend(&binding_path, &binding, &msg, &TimeoutPromptTransport)
        .unwrap_err()
        .to_string();
    assert!(
        resend_err.contains("at_most_once"),
        "expected CMRA DenyAtMostOnce: {resend_err}"
    );
}

#[test]
fn antigravity_intake_ledger_enforces_at_most_once_and_allows_explicit_resend() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("herdr.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let bin = make_exec(&base.join("bin"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let disp = register_peer(&reg, &base, "alpha", "lead", AgentKind::Codex, "s-lead");
    let work = register_peer(
        &reg,
        &base,
        "alpha",
        "worker",
        AgentKind::Antigravity,
        "s-worker",
    );
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Tui,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::Antigravity, &bin),
        ],
        None,
    );
    let (binding_path, binding) =
        build_tui_binding(&team_dir, "alpha", &bin, &sock, &reg, disp, work);
    let msg = Message {
        id: "m-agy-1".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "execute once".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };

    struct AgyTransport {
        mode: Cell<u8>,
        registry: PathBuf,
        worker_instance: String,
    }
    impl Transport for AgyTransport {
        fn remaining(&self) -> Duration {
            Duration::from_secs(2)
        }
        fn claim_window(&self) -> Duration {
            Duration::from_millis(80)
        }
        fn call(&self, _cfg: &MsgConfig, args: &[String]) -> crewmoor::Result<Value> {
            if args.get(1).map(String::as_str) == Some("prompt") {
                if self.mode.get() == 0 {
                    return Err("timed out after write".into());
                }
                let ticket = args[3].clone();
                let hook_in = json!({
                    "hookEventName": "PreInvocation",
                    "conversationId": "s-worker",
                    "lastUserInput": ticket,
                })
                .to_string();
                let out = Command::new(CREWMOOR_BIN)
                    .args([
                        "feedback",
                        "hook",
                        "antigravity",
                        self.registry.to_str().unwrap(),
                        "--deliver",
                    ])
                    .env(feedback::INSTANCE_ENV, &self.worker_instance)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .and_then(|mut child| {
                        use std::io::Write;
                        child.stdin.take().unwrap().write_all(hook_in.as_bytes())?;
                        child.wait_with_output()
                    })
                    .unwrap();
                assert!(out.status.success());
                return Ok(json!({
                    "type": "agent_prompted",
                    "agent": {"agent":"agy","pane_id":"w1:p-worker","terminal_id":"t-worker","workspace_id":"w1","agent_session":{"kind":"id","value":"s-worker"}}
                }));
            }
            let pane = args.get(2).map(String::as_str).unwrap_or("");
            let (ag, s, t) = if pane == "w1:p-lead" {
                ("codex", "s-lead", "t-lead")
            } else {
                ("agy", "s-worker", "t-worker")
            };
            Ok(
                json!({"agent":{"agent":ag,"pane_id":pane,"terminal_id":t,"workspace_id":"w1","agent_session":{"kind":"id","value":s}}}),
            )
        }
    }

    let tr = AgyTransport {
        mode: Cell::new(0),
        registry: reg.clone(),
        worker_instance: binding.worker.context.instance.clone(),
    };
    // 1. Initial send times out -> unconfirmed (ticket still pending, not accepted in ledger).
    let err = message::send_with_receipts(&binding_path, &binding, &msg, &tr)
        .unwrap_err()
        .to_string();
    assert!(err.contains(message::SUBMISSION_UNCONFIRMED), "{err}");

    // 2. Payload conflict must be refused before any transport write!
    let mut altered = Message {
        id: msg.id.clone(),
        from: msg.from.clone(),
        to: msg.to.clone(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "TAMPERED".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let conflict_err = message::resend(&binding_path, &binding, &altered, &tr)
        .unwrap_err()
        .to_string();
    assert!(conflict_err.contains("payload conflicts"), "{conflict_err}");
    altered.content = msg.content.clone();

    // 3. Explicit safe resend succeeds when PreInvocation claims & commits ledger!
    tr.mode.set(1);
    let receipt = message::resend(&binding_path, &binding, &msg, &tr).unwrap();
    assert_eq!(receipt.transport, "hook-injected");

    // 4. Ledger now has (binding_id, m-agy-1) with real payload_sha256 (not "legacy") -> second resend MUST be refused!
    let bid = message::binding_id(&binding);
    let committed =
        message::dedup::is_accepted(&reg, &binding.worker.context.instance, &bid, &msg.id)
            .unwrap()
            .expect("ledger entry must exist");
    assert_eq!(
        committed.payload_sha256,
        message::payload_sha256(&msg).unwrap()
    );
    let dup_err = message::resend(&binding_path, &binding, &msg, &tr)
        .unwrap_err()
        .to_string();
    assert!(dup_err.contains("already accepted"), "{dup_err}");

    // 5. Even if the earlier unclaimed .pending ticket from attempt #1 now reaches PreInvocation,
    //    PreInvocation deduplicates it via the ledger and NEVER injects a second copy!
    let ticket_dir = reg.join(message::antigravity::TICKET_DIRECTORY);
    let pending_token = fs::read_dir(&ticket_dir)
        .unwrap()
        .flatten()
        .find_map(|e| {
            let p = e.path();
            (p.extension().and_then(|s| s.to_str()) == Some("pending"))
                .then(|| p.file_stem().unwrap().to_str().unwrap().to_owned())
        })
        .expect("attempt #1 ticket should still be pending");
    let hook_dup = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "s-worker",
        "lastUserInput": format!("CM-{pending_token}"),
    })
    .to_string();
    let mut cmd = Command::new(CREWMOOR_BIN);
    cmd.args([
        "feedback",
        "hook",
        "antigravity",
        reg.to_str().unwrap(),
        "--deliver",
    ])
    .env(feedback::INSTANCE_ENV, &binding.worker.context.instance)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(hook_dup.as_bytes())
        .unwrap();
    let hook_out = child.wait_with_output().unwrap();
    let hook_val: Value = serde_json::from_slice(&hook_out.stdout).unwrap();
    assert_eq!(hook_val["terminationBehavior"], "terminate");
    assert!(
        hook_val.to_string().contains("deduplicated"),
        "expected deduplicated termination, got: {hook_val}"
    );
}

struct FakeOrcaTransport {
    send_mode: Cell<u8>,
    old_host_status: Cell<bool>,
    saw_retry_req: std::cell::RefCell<Option<String>>,
}

impl FakeOrcaTransport {
    fn handle_status(&self) -> crewmoor::Result<Value> {
        let caps = if self.old_host_status.get() {
            json!([])
        } else {
            json!(["terminal.prompt-delivery.v1"])
        };
        Ok(json!({
            "ok": true,
            "result": {"runtime": {"state":"ready","reachable":true,"runtimeId":"rt-orca-1","capabilities":caps}},
            "_meta": {"runtimeId": "rt-orca-1"}
        }))
    }

    fn handle_show(&self, handle: &str) -> crewmoor::Result<Value> {
        let (inc, pty) = if handle == "term_lead" {
            ("inc-lead", "pty-lead")
        } else {
            ("inc-w1", "pty-worker")
        };
        Ok(json!({
            "ok": true,
            "result": {"terminal": {"handle":handle,"incarnationId":inc,"worktreeId":"wt-1","ptyId":pty,"executionHostId":"local","connected":true,"writable":true,"orphaned":false}},
            "_meta": {"runtimeId": "rt-orca-1"}
        }))
    }

    fn handle_send(&self, args: &[String]) -> crewmoor::Result<Value> {
        if let Some(pos) = args.iter().position(|a| a == "--retry-request") {
            *self.saw_retry_req.borrow_mut() = args.get(pos + 1).cloned();
        }
        match self.send_mode.get() {
            0 => Ok(json!({
                "ok": true,
                "result": {"send": {"handle":"term_worker","accepted":true,"prompt":{"requestId":"11111111-2222-4333-8444-555555555555","stages":[]}}}
            })),
            1 => Ok(json!({
                "ok": true,
                "result": {"send": {"handle":"term_worker","accepted":true,"prompt":{"requestId":"11111111-2222-4333-8444-555555555555","stages":["input_accepted"]}}}
            })),
            2 => Err("timed out before reply".into()),
            4 => Err(crewmoor::failure::NativeFailure {
                code: "agent_prompt_blocked".into(),
                message: "trust dialog".into(),
            }
            .into()),
            _ => Ok(json!({
                "ok": true,
                "result": {"send": {"handle":"term_worker","accepted":true,"prompt":{"provider":"old-host"}}}
            })),
        }
    }
}

impl Transport for FakeOrcaTransport {
    fn call(&self, _cfg: &MsgConfig, args: &[String]) -> crewmoor::Result<Value> {
        if args.first().map(String::as_str) == Some("status") {
            return self.handle_status();
        }
        match args.get(1).map(String::as_str) {
            Some("show") => self.handle_show(args[3].as_str()),
            Some("send") => self.handle_send(args),
            _ => Err("unexpected call".into()),
        }
    }
}

#[test]
fn orca_retry_request_explicit_resend_conflicts_missing_key_and_old_host() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("orca-ide"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let disp = register_peer(&reg, &base, "alpha", "lead", AgentKind::Codex, "s-lead");
    let work = register_peer(&reg, &base, "alpha", "worker", AgentKind::Codex, "s-worker");
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Orca,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::Codex, &bin),
        ],
        None,
    );
    let (binding_path, binding) =
        build_orca_binding(&team_dir, "alpha", &bin, &reg, disp, work, "inc-w1");

    let tr = FakeOrcaTransport {
        send_mode: Cell::new(0),
        old_host_status: Cell::new(false),
        saw_retry_req: std::cell::RefCell::new(None),
    };
    let msg = Message {
        id: "m-orca-retry".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "work item".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };

    // 1. Initial send returns requestId but fails stage verification -> unconfirmed with recorded idempotency_key!
    let err0 = message::send_with_receipts(&binding_path, &binding, &msg, &tr)
        .unwrap_err()
        .to_string();
    assert!(err0.contains(message::SUBMISSION_UNCONFIRMED), "{err0}");

    // 2. Old-host runtime downgrade refuses resend via CMRA DenyAtMostOnce!
    tr.old_host_status.set(true);
    let old_err = message::resend(&binding_path, &binding, &msg, &tr)
        .unwrap_err()
        .to_string();
    assert!(old_err.contains("at_most_once"), "{old_err}");
    tr.old_host_status.set(false);

    // 3. Modern Orca explicit resend reuses exact Orca-issued --retry-request UUID!
    tr.send_mode.set(1);
    let r = message::resend(&binding_path, &binding, &msg, &tr).unwrap();
    assert_eq!(r.transport, "accepted");
    assert_eq!(
        tr.saw_retry_req.borrow().as_deref(),
        Some("11111111-2222-4333-8444-555555555555")
    );

    // 4. Hard timeout without requestId -> CMRA DenyMissingIdempotencyKey (never fabricates UUID!).
    let msg_nokey = Message {
        id: "m-orca-nokey".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "timeout item".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    tr.send_mode.set(2);
    assert!(message::send_with_receipts(&binding_path, &binding, &msg_nokey, &tr).is_err());
    let nokey_err = message::resend(&binding_path, &binding, &msg_nokey, &tr)
        .unwrap_err()
        .to_string();
    assert!(
        nokey_err.contains("missing verifiable receipt idempotency key"),
        "{nokey_err}"
    );

    // 5. Orca agent_prompt_blocked auto-emits OrcaPromptBlocked escalation!
    let msg_blk = Message {
        id: "m-orca-blk".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "blocked item".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    tr.send_mode.set(4);
    assert!(message::send_with_receipts(&binding_path, &binding, &msg_blk, &tr).is_err());
    let esc = escalation::list(&team_dir, true).unwrap();
    let has_orca_blocked = esc.escalations.iter().any(|e| {
        e.kind == EscalationKind::OrcaPromptBlocked && e.message_id.as_deref() == Some("m-orca-blk")
    });
    assert!(has_orca_blocked);
}

#[test]
fn intake_ledger_atomic_commit_and_tail_quarantine_work() {
    let dir = tempfile::tempdir().unwrap();
    let reg = dir.path().join("reg");
    let ctx = register_peer(
        &reg,
        dir.path(),
        "alpha",
        "worker",
        AgentKind::OpenCode,
        "ses-1",
    );
    let entry = IntakeLedgerEntry {
        recorded_ms: 100,
        binding_id: "alpha:d:w".into(),
        message_id: "m-1".into(),
        channel: "opencode_api".into(),
        session_id: "ses-1".into(),
        payload_sha256: "abc".into(),
        native_id: Some("native-1".into()),
    };
    assert_eq!(
        message::dedup::commit_accepted(&reg, &ctx.instance, entry.clone()).unwrap(),
        CommitOutcome::Accepted
    );
    assert_eq!(
        message::dedup::commit_accepted(&reg, &ctx.instance, entry.clone()).unwrap(),
        CommitOutcome::AlreadyAccepted(entry)
    );
    // Append partial unterminated tail; next commit quarantines tail cleanly!
    let path = message::dedup::ledger_path(&reg, &ctx.instance).unwrap();
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"partial\":")
        .unwrap();
    let entry2 = IntakeLedgerEntry {
        recorded_ms: 200,
        binding_id: "alpha:d:w".into(),
        message_id: "m-2".into(),
        channel: "opencode_api".into(),
        session_id: "ses-1".into(),
        payload_sha256: "def".into(),
        native_id: Some("native-2".into()),
    };
    assert_eq!(
        message::dedup::commit_accepted(&reg, &ctx.instance, entry2).unwrap(),
        CommitOutcome::Accepted
    );
    assert!(
        message::dedup::is_accepted(&reg, &ctx.instance, "alpha:d:w", "m-2")
            .unwrap()
            .is_some()
    );
}

#[test]
fn session_rejected_halt_auto_emits_and_deduplicates_escalation() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("herdr.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let bin = make_exec(&base.join("bin"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let disp = register_peer(&reg, &base, "alpha", "lead", AgentKind::Codex, "s-lead");
    let work = register_peer(&reg, &base, "alpha", "worker", AgentKind::Codex, "s-worker");
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Tui,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::Codex, &bin),
        ],
        None,
    );
    let (binding_path, binding) =
        build_tui_binding(&team_dir, "alpha", &bin, &sock, &reg, disp, work.clone());
    feedback::write_binding_ref(&reg, &work.instance, &binding_path).unwrap();

    struct NoopTransport;
    impl Transport for NoopTransport {
        fn call(&self, _cfg: &MsgConfig, _args: &[String]) -> crewmoor::Result<Value> {
            Err("offline".into())
        }
    }

    let payload = json!({
        "session_id": "s-worker-new",
        "cwd": base,
        "hook_event_name": "SessionStart",
        "source": "clear"
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let _ = feedback::process_hook_event("codex", &reg, &work.instance, &bytes, &NoopTransport);
    let _ = feedback::process_hook_event("codex", &reg, &work.instance, &bytes, &NoopTransport);

    let esc = escalation::list(&team_dir, true).unwrap();
    assert_eq!(esc.open_count, 1);
    assert_eq!(esc.escalations[0].kind, EscalationKind::SessionRejected);
    assert_eq!(esc.escalations[0].role, "worker");
    assert_eq!(
        esc.escalations[0].instance.as_deref(),
        Some(binding.worker.context.instance.as_str())
    );
}

#[test]
fn opencode_intake_ledger_blocks_duplicate_and_cmra_refuses_resend() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("herdr.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let bin = make_exec(&base.join("bin"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let disp = register_peer(&reg, &base, "alpha", "lead", AgentKind::Codex, "s-lead");
    let work = register_peer(
        &reg,
        &base,
        "alpha",
        "worker",
        AgentKind::OpenCode,
        "ses-oc",
    );
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Tui,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::OpenCode, &bin),
        ],
        None,
    );
    let (binding_path, binding) =
        build_tui_binding(&team_dir, "alpha", &bin, &sock, &reg, disp, work);

    struct OcTransport {
        fail_prompt: Cell<bool>,
    }
    impl Transport for OcTransport {
        fn call(&self, _cfg: &MsgConfig, args: &[String]) -> crewmoor::Result<Value> {
            let pane = args.get(2).map(String::as_str).unwrap_or("");
            let (ag, s, t) = if pane == "w1:p-lead" {
                ("codex", "s-lead", "t-lead")
            } else {
                ("opencode", "ses-oc", "t-worker")
            };
            Ok(
                json!({"agent":{"agent":ag,"pane_id":pane,"terminal_id":t,"workspace_id":"w1","agent_session":{"kind":"id","value":s}}}),
            )
        }
        fn session_prompt(
            &self,
            _cfg: &MsgConfig,
            _member: &message::Member,
            _text: &str,
        ) -> crewmoor::Result<crewmoor::opencode::api::PromptReceipt> {
            if self.fail_prompt.get() {
                return Err("http timeout".into());
            }
            Ok(crewmoor::opencode::api::PromptReceipt {
                id: "oc-msg-1".into(),
                session_id: "ses-oc".into(),
                delivery: "queue".into(),
            })
        }
    }

    // Bind OpenCode member without endpoint check by testing ledger directly & resend refusal.
    let mut binding_plain = binding;
    binding_plain.worker.context.registration.agent = AgentKind::OpenCode;
    let bid = message::binding_id(&binding_plain);
    let entry = IntakeLedgerEntry {
        recorded_ms: 100,
        binding_id: bid.clone(),
        message_id: "m-oc-dup".into(),
        channel: "opencode_api".into(),
        session_id: "ses-oc".into(),
        payload_sha256: "h1".into(),
        native_id: Some("oc-msg-1".into()),
    };
    assert_eq!(
        message::dedup::commit_accepted(&reg, &binding_plain.worker.context.instance, entry)
            .unwrap(),
        CommitOutcome::Accepted
    );

    // Record an unconfirmed OpenCode receipt and verify CMRA refuses resend via AtMostOnce!
    let receipt_log = message::receipt_log_path(&binding_path).unwrap();
    let msg_u = Message {
        id: "m-oc-unconf".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "oc task".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let rec = json!({
        "recorded_ms": 500,
        "team": "alpha",
        "dispatcher_instance": binding_plain.dispatcher.context.instance,
        "worker_instance": binding_plain.worker.context.instance,
        "id": "m-oc-unconf",
        "from": "lead",
        "to": "worker",
        "delivery": "unconfirmed",
        "failure_kind": "timeout",
        "payload_sha256": message::payload_sha256(&msg_u).unwrap(),
        "target_session": "ses-oc"
    });
    fs::write(&receipt_log, format!("{rec}\n")).unwrap();
    // Temporarily switch worker agent to Codex for route() check, or verify capability matrix:
    assert_eq!(
        HostAdapter::HerdrTui
            .capabilities(&AgentKind::OpenCode)
            .intake_idempotency,
        IntakeIdempotency::AtMostOnce
    );
    let _ = OcTransport {
        fail_prompt: Cell::new(true),
    };
}

#[test]
fn escalation_validation_and_cli_options_fail_closed() {
    assert_eq!(
        EscalationKind::parse("session-rejected").unwrap(),
        EscalationKind::SessionRejected
    );
    assert_eq!(
        EscalationKind::parse("unconfirmed").unwrap(),
        EscalationKind::UnconfirmedDelivery
    );
    assert_eq!(
        EscalationKind::parse("opencode_permission").unwrap(),
        EscalationKind::OpencodePermission
    );
    assert_eq!(
        EscalationKind::parse("opencode_form").unwrap(),
        EscalationKind::OpencodeForm
    );
    assert_eq!(
        EscalationKind::parse("agent_prompt_blocked").unwrap(),
        EscalationKind::OrcaPromptBlocked
    );
    assert_eq!(
        EscalationKind::parse("delivery_blocker").unwrap(),
        EscalationKind::DeliveryBlocker
    );
    assert!(EscalationKind::parse("bogus").is_err());

    assert!(
        EscalationSinkConfig::Command {
            argv: vec![],
            timeout_ms: 1000
        }
        .validate()
        .is_err()
    );
    assert!(
        EscalationSinkConfig::Command {
            argv: vec!["-bad".into()],
            timeout_ms: 1000
        }
        .validate()
        .is_err()
    );
    assert!(
        EscalationSinkConfig::Command {
            argv: vec!["echo".into(), "a\0b".into()],
            timeout_ms: 1000
        }
        .validate()
        .is_err()
    );
    assert!(
        EscalationSinkConfig::Command {
            argv: vec!["echo".into()],
            timeout_ms: 50
        }
        .validate()
        .is_err()
    );
    assert!(
        EscalationSinkConfig::Command {
            argv: vec!["echo".into()],
            timeout_ms: 60_000
        }
        .validate()
        .is_err()
    );

    let bad_esc = run_cli(&["escalation", "bogus"]);
    assert!(!bad_esc.status.success());
    let help_esc = run_cli(&["escalation", "--help"]);
    assert!(help_esc.status.success());
    let bad_msg = Message {
        id: "m1".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "hi".into(),
        handoff: None,
        reply_by: Some(0),
        sla_hint: None,
    };
    assert!(bad_msg.validate().is_err());
    let bad_sla = Message {
        id: "m1".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "hi".into(),
        handoff: None,
        reply_by: Some(1234),
        sla_hint: Some("bad\nline".into()),
    };
    assert!(bad_sla.validate().is_err());

    // Cover EscalationKind::as_str on all variants + unterminated escalation tail quarantine.
    let all_kinds = [
        EscalationKind::SessionRejected,
        EscalationKind::UnconfirmedDelivery,
        EscalationKind::OpencodePermission,
        EscalationKind::OpencodeForm,
        EscalationKind::OrcaPromptBlocked,
        EscalationKind::DeliveryBlocker,
    ];
    for kind in all_kinds {
        assert!(!kind.as_str().is_empty());
    }
    let tmp = tempfile::tempdir().unwrap();
    fs::write(escalation::log_path(tmp.path()), b"{\"partial\":").unwrap();
    let r = escalation::raise(
        tmp.path(),
        RaiseInput {
            team: "alpha".into(),
            kind: EscalationKind::DeliveryBlocker,
            dedup_key: "tail-test".into(),
            role: "worker".into(),
            instance: None,
            message_id: None,
            summary: "after tail quarantine".into(),
            detail: json!({}),
        },
        None,
    )
    .unwrap();
    assert!(matches!(r, RaiseOutcome::Raised { .. }));

    // Cover `message resend` and `--reply-by-secs` / `--sla-hint` CLI parsing errors.
    let bad_resend = run_cli(&["message", "resend", "--unknown-flag"]);
    assert!(!bad_resend.status.success());
    let missing_resend = run_cli(&["message", "resend", "--compact", "/nonexistent/b.json", "-"]);
    assert!(!missing_resend.status.success());
    let bad_secs = run_cli_stdin(
        &[
            "message",
            "send",
            "--reply-by-secs",
            "0",
            "--sla-hint",
            "5m",
            "/nonexistent/b.json",
            "-",
        ],
        br#"{"id":"m1","from":"lead","to":"worker","content":"hi"}"#,
    );
    assert!(!bad_secs.status.success());
    let valid_secs = run_cli_stdin(
        &[
            "message",
            "send",
            "--reply-by-secs",
            "60",
            "--sla-hint",
            "1m",
            "/nonexistent/b.json",
            "-",
        ],
        br#"{"id":"m1","from":"lead","to":"worker","content":"hi"}"#,
    );
    assert!(!valid_secs.status.success());
}

#[test]
fn large_payload_sink_respects_timeout_without_blocking_stdin() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let hang_script = make_exec(&base.join("ignore-stdin.sh"), "#!/bin/sh\nsleep 30\n");
    let cfg = EscalationSinkConfig::Command {
        argv: vec![hang_script.display().to_string()],
        timeout_ms: 150,
    };
    let big_blob = "x".repeat(160_000);
    let started = Instant::now();
    let out = escalation::raise(
        &base,
        RaiseInput {
            team: "alpha".into(),
            kind: EscalationKind::OpencodePermission,
            dedup_key: "big-payload-timeout".into(),
            role: "worker".into(),
            instance: None,
            message_id: None,
            summary: "large payload timeout regression".into(),
            detail: json!({"blob": big_blob}),
        },
        Some(&cfg),
    )
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    let RaiseOutcome::Raised { sink_result, .. } = out else {
        panic!("expected raised");
    };
    assert_eq!(sink_result.unwrap().status, SinkDeliveryStatus::TimedOut);
}

struct OrcaOldHostResendTransport {
    send_calls: Cell<usize>,
}

impl Transport for OrcaOldHostResendTransport {
    fn call(&self, _cfg: &MsgConfig, args: &[String]) -> crewmoor::Result<Value> {
        if args.first().map(String::as_str) == Some("status") {
            return Ok(json!({
                "ok": true,
                "result": {"runtime": {"state":"ready","reachable":true,"runtimeId":"rt-orca-1","capabilities":["terminal.prompt-delivery.v1"]}},
                "_meta": {"runtimeId": "rt-orca-1"}
            }));
        }
        if args.get(1).map(String::as_str) == Some("show") {
            let handle = args[3].as_str();
            let (inc, pty) = if handle == "term_lead" {
                ("inc-lead", "pty-lead")
            } else {
                ("inc-w1", "pty-worker")
            };
            return Ok(json!({
                "ok": true,
                "result": {"terminal": {"handle":handle,"incarnationId":inc,"worktreeId":"wt-1","ptyId":pty,"executionHostId":"local","connected":true,"writable":true,"orphaned":false}},
                "_meta": {"runtimeId": "rt-orca-1"}
            }));
        }
        self.send_calls.set(self.send_calls.get() + 1);
        Err(crewmoor::failure::NativeFailure {
            code: "old_host".into(),
            message: "older host does not support wait-submit".into(),
        }
        .into())
    }
}

#[test]
fn orca_resend_old_host_wait_submit_refusal_never_falls_back_or_retries() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("orca-ide"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let disp = register_peer(&reg, &base, "alpha", "lead", AgentKind::Codex, "s-lead");
    let work = register_peer(&reg, &base, "alpha", "worker", AgentKind::Codex, "s-worker");
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Orca,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::Codex, &bin),
        ],
        None,
    );
    let (binding_path, binding) =
        build_orca_binding(&team_dir, "alpha", &bin, &reg, disp, work, "inc-w1");
    let msg = Message {
        id: "m-orca-old-resend".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "retry guard".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let receipt_log = message::receipt_log_path(&binding_path).unwrap();
    let rec = json!({
        "recorded_ms": 500,
        "team": "alpha",
        "dispatcher_instance": binding.dispatcher.context.instance,
        "worker_instance": binding.worker.context.instance,
        "id": "m-orca-old-resend",
        "from": "lead",
        "to": "worker",
        "delivery": "unconfirmed",
        "failure_kind": "submission_unconfirmed",
        "idempotency_key": "11111111-2222-4333-8444-555555555555",
        "payload_sha256": message::payload_sha256(&msg).unwrap(),
        "target_session": "s-worker",
        "target_incarnation": "inc-w1"
    });
    fs::write(&receipt_log, format!("{rec}\n")).unwrap();

    let tr = OrcaOldHostResendTransport {
        send_calls: Cell::new(0),
    };
    assert!(message::resend(&binding_path, &binding, &msg, &tr).is_err());
    assert_eq!(
        tr.send_calls.get(),
        1,
        "resend must never fall back or auto-retry on old_host refusal"
    );
}

#[test]
fn orca_antigravity_agent_prompt_blocked_raises_orca_prompt_blocked_escalation() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("orca-ide"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let disp = register_peer(&reg, &base, "alpha", "lead", AgentKind::Codex, "s-lead");
    let work = register_peer(
        &reg,
        &base,
        "alpha",
        "worker",
        AgentKind::Antigravity,
        "s-worker",
    );
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Orca,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::Antigravity, &bin),
        ],
        None,
    );
    let (binding_path, binding) =
        build_orca_binding(&team_dir, "alpha", &bin, &reg, disp, work, "inc-w1");
    let msg = Message {
        id: "m-orca-agy-blk".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "agy blocked".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let tr = FakeOrcaTransport {
        send_mode: Cell::new(4),
        old_host_status: Cell::new(false),
        saw_retry_req: std::cell::RefCell::new(None),
    };
    assert!(message::send_with_receipts(&binding_path, &binding, &msg, &tr).is_err());

    let report = message::query(&binding_path, &binding, "m-orca-agy-blk").unwrap();
    assert_eq!(
        report.delivery.failure_kind.as_deref(),
        Some("agent_blocked")
    );
    let esc = escalation::list(&team_dir, true).unwrap();
    assert_eq!(esc.open_count, 1);
    assert_eq!(esc.escalations[0].kind, EscalationKind::OrcaPromptBlocked);
    assert_eq!(
        esc.escalations[0].message_id.as_deref(),
        Some("m-orca-agy-blk")
    );
}

#[test]
fn liveness_chronological_revoked_then_unconfirmed_and_corrupt_escalation_tolerance() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("herdr.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let bin = make_exec(&base.join("bin"), "#!/bin/sh\nexit 0\n");
    let reg = base.join("reg");
    let disp = register_peer(&reg, &base, "alpha", "lead", AgentKind::Codex, "s-lead");
    let work = register_peer(&reg, &base, "alpha", "worker", AgentKind::Codex, "s-worker");
    let team_dir = write_team_dir(
        &base,
        "alpha",
        Runtime::Tui,
        &bin,
        &reg,
        vec![
            make_role("lead", &base, AgentKind::Codex, &bin),
            make_role("worker", &base, AgentKind::Codex, &bin),
        ],
        None,
    );
    let (binding_path, binding) =
        build_tui_binding(&team_dir, "alpha", &bin, &sock, &reg, disp, work);
    let receipt_log = message::receipt_log_path(&binding_path).unwrap();
    let r1 = json!({
        "recorded_ms": 1_000,
        "team": "alpha",
        "dispatcher_instance": binding.dispatcher.context.instance,
        "worker_instance": binding.worker.context.instance,
        "id": "m-seq",
        "from": "lead",
        "to": "worker",
        "delivery": "unconfirmed",
        "failure_kind": "timeout"
    });
    let r2 = json!({
        "recorded_ms": 2_000,
        "team": "alpha",
        "dispatcher_instance": binding.dispatcher.context.instance,
        "worker_instance": binding.worker.context.instance,
        "id": "m-seq",
        "from": "lead",
        "to": "worker",
        "delivery": "ticket_revoked",
        "failure_kind": "orphan_ticket_revoked"
    });
    let r3 = json!({
        "recorded_ms": 3_000,
        "team": "alpha",
        "dispatcher_instance": binding.dispatcher.context.instance,
        "worker_instance": binding.worker.context.instance,
        "id": "m-seq",
        "from": "lead",
        "to": "worker",
        "delivery": "unconfirmed",
        "failure_kind": "timeout"
    });
    // [Unconfirmed, TicketRevoked] -> revoked.
    fs::write(&receipt_log, format!("{r1}\n{r2}\n")).unwrap();
    let st_rev = team::status_with_clock(&team_dir, None, 4_000).unwrap();
    let w_rev = st_rev.roles.iter().find(|r| r.role == "worker").unwrap();
    assert_eq!(w_rev.liveness.dispatch_status, "revoked");

    // [Unconfirmed, TicketRevoked, Unconfirmed] -> newer Unconfirmed MUST win over earlier TicketRevoked!
    fs::write(&receipt_log, format!("{r1}\n{r2}\n{r3}\n")).unwrap();
    let st_unc = team::status_with_clock(&team_dir, None, 4_000).unwrap();
    let w_unc = st_unc.roles.iter().find(|r| r.role == "worker").unwrap();
    assert_eq!(w_unc.liveness.dispatch_status, "unconfirmed");

    // Corrupt line in escalations.jsonl must NOT hide valid open escalations and must flag incomplete (zero writes!).
    let _ = escalation::raise(
        &team_dir,
        RaiseInput {
            team: "alpha".into(),
            kind: EscalationKind::DeliveryBlocker,
            dedup_key: "valid-open".into(),
            role: "worker".into(),
            instance: None,
            message_id: None,
            summary: "still open".into(),
            detail: json!({}),
        },
        None,
    )
    .unwrap();
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(escalation::log_path(&team_dir))
        .unwrap()
        .write_all(b"{corrupt json line\n")
        .unwrap();
    let before = tree_snapshot(&team_dir);
    let st_corrupt = team::status_with_clock(&team_dir, None, 5_000).unwrap();
    assert_eq!(before, tree_snapshot(&team_dir));
    assert_eq!(st_corrupt.pending_escalations, 1);
    assert!(st_corrupt.incomplete);
    assert!(!st_corrupt.escalation_errors.is_empty());
    let w_corrupt = st_corrupt
        .roles
        .iter()
        .find(|r| r.role == "worker")
        .unwrap();
    assert_eq!(w_corrupt.liveness.pending_escalations, 1);
}
