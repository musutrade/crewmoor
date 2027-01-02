//! Deterministic regression tests for all Phase 1 (Issue #140 / CMRA v1) P0/P1 invariants.

use crewmoor::{
    config::{AgentKind, Config, Host, Runtime},
    decisions::lifecycle::{self as dl, CompactErrorKind, CompactFailureClass, OperateCommand},
    decisions::message_protocol::{self as dm, ReceiptStatus, SendOutcome},
    engine, feedback,
    message::{self, Binding, Message, Native, Transport},
    native::Runner,
    record::{Phase, Record},
    team,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
};

struct UnusedRunner;
impl Runner for UnusedRunner {
    fn boot(&self, _: &Record) -> crewmoor::Result<crewmoor::process::Identity> {
        Err("runner should not boot".into())
    }
    fn call(&self, _: &Record, _: &[String]) -> crewmoor::Result<Value> {
        Err("runner should not be called".into())
    }
    fn absent(&self, _: &Record, _: &[String]) -> crewmoor::Result<()> {
        Err("runner should not check absent".into())
    }
}

struct MismatchTabRunner {
    server_version: String,
    socket: String,
}
impl Runner for MismatchTabRunner {
    fn boot(&self, _: &Record) -> crewmoor::Result<crewmoor::process::Identity> {
        Err("host mode never boots".into())
    }
    fn call(&self, _: &Record, args: &[String]) -> crewmoor::Result<Value> {
        if args.first().map(String::as_str) == Some("status") {
            return Ok(json!({"version": self.server_version, "socket": self.socket}));
        }
        if args.first().map(String::as_str) == Some("tab") {
            return Ok(json!({
                "root_pane": {
                    "pane_id": "p-mis",
                    "terminal_id": "t-mis",
                    "workspace_id": "w-foreign-user"
                },
                "tab": { "tab_id": "tb-mis" }
            }));
        }
        Err(format!("unexpected call: {args:?}").into())
    }
    fn absent(&self, _: &Record, _: &[String]) -> crewmoor::Result<()> {
        Ok(())
    }
}

fn make_exec(path: &Path) -> PathBuf {
    fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_path_buf()
}

fn sample_tui_config(dir: &Path, socket: &Path) -> Config {
    let bin = make_exec(&dir.join("agent-bin"));
    Config {
        schema_version: None,
        team: "alpha".into(),
        role: "dev".into(),
        runtime: Runtime::Tui,
        cwd: dir.to_path_buf(),
        store: dir.join("store"),
        endpoint_dir: None,
        runtime_binary: bin.clone(),
        runtime_version: "herdr 0.9.5".into(),
        agent: AgentKind::Codex,
        agent_executable: bin,
        agent_version: None,
        agent_args: Vec::new(),
        host_spec: Some(crewmoor::host::spec::HostConfig::HerdrTui {
            host: Some(Host {
                socket: socket.to_path_buf(),
                server_version: "0.9.5".into(),
                workspace_id: None,
            }),
            workspace_label: None,
            team_workspace: Some("w-team".into()),
        }),
        feedback_instance: None,
        initial_prompt: None,
        opencode: None,
        feedback_registry: None,
        tool_guard: None,
        label: None,
        trust_cwd: false,
        defer_initial_prompt: false,
        auto_compact_override: None,
    }
}

#[test]
fn engine_stop_refuses_stop_unstarted_for_unknown_outcome_and_intent_phases() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("host.sock");
    let _listener = UnixListener::bind(&sock).unwrap();

    for phase in [Phase::UnknownOutcome, Phase::ServerRequestIntent] {
        let root = base.join(format!("rec-{}", phase as u8));
        let mut record = Record::prepare(sample_tui_config(&base, &sock), &root).unwrap();
        let binding_file = base.join("store/alpha.dev.json");
        assert!(binding_file.exists());
        record.phase = phase;
        record.request_issued = false;
        record.server = None;
        record.handle = None;
        record.save().unwrap();

        assert!(engine::stop(&mut record, &UnusedRunner).is_err());
        assert!(
            binding_file.exists(),
            "binding must NOT be released via stop_unstarted for {phase:?}"
        );
        let _ = fs::remove_file(&binding_file);
    }
}

#[test]
fn engine_operate_invalid_cmd_and_stopped_inspect_never_corrupt_to_unknown_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("host.sock");
    let _listener = UnixListener::bind(&sock).unwrap();

    let root = base.join("rec-stopped");
    let mut record = Record::prepare(sample_tui_config(&base, &sock), &root).unwrap();
    record.phase = Phase::TargetStoppedHostRetained;
    record.save().unwrap();

    assert!(engine::operate("bogus-cmd", &root).is_err());
    assert_eq!(
        Record::load(&root).unwrap().phase,
        Phase::TargetStoppedHostRetained
    );

    assert!(engine::operate("inspect", &root).is_err());
    assert_eq!(
        Record::load(&root).unwrap().phase,
        Phase::TargetStoppedHostRetained
    );

    let noop = engine::operate("stop", &root).unwrap();
    assert_eq!(noop.phase, Phase::TargetStoppedHostRetained);
    assert!(!dl::should_preserve_unknown_outcome(
        OperateCommand::Invalid,
        dl::Phase::Observed,
        true
    ));
}

#[test]
fn tui_workspace_mismatch_never_persists_workspace_owned_true() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("host.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let root = base.join("rec-ws");
    let mut record = Record::prepare(sample_tui_config(&base, &sock), &root).unwrap();
    let runner = MismatchTabRunner {
        server_version: "0.9.5".into(),
        socket: sock.display().to_string(),
    };
    let err = crewmoor::tui::create(&mut record, &runner)
        .unwrap_err()
        .to_string();
    assert!(err.contains("outside the team workspace"), "{err}");
    let saved = Record::load(&root).unwrap();
    assert_eq!(saved.tui_workspace_owned(), Some(false));
}

#[test]
fn core_reserved_team_names_rejected_in_config_and_team_validation() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("bin"));
    for reserved in [
        "context",
        "binding",
        "tool-policy",
        "launch",
        "rotations",
        "record",
        "team",
    ] {
        let mut cfg = sample_tui_config(&base, &base.join("s.sock"));
        cfg.runtime = Runtime::Core;
        cfg.host_spec = Some(crewmoor::host::spec::HostConfig::HerdrCore {
            app: None,
            app_target: Some(base.join("app.toml")),
            team_project: None,
        });
        cfg.team = reserved.into();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("reserved"), "{reserved}: {err}");

        let t = sample_core_team(&base, &bin, reserved);
        let t_err = t.validate().unwrap_err().to_string();
        assert!(t_err.contains("reserved"), "{reserved}: {t_err}");
    }
}

fn sample_core_team(base: &Path, bin: &Path, name: &str) -> team::Team {
    team::Team {
        schema_version: None,
        team: name.into(),
        task: "task-140".into(),
        runtime: Runtime::Core,
        runtime_binary: bin.to_path_buf(),
        runtime_version: "hc 0.1.23".into(),
        host_spec: Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
            app_target: Some(base.join("app.toml")),
        }),
        feedback_registry: base.join("reg"),
        evidence: feedback::Evidence::Synthetic,
        dispatcher: "lead".into(),
        escalation_sink: None,
        roles: vec![
            sample_role("lead", base, bin),
            sample_role("worker", base, bin),
        ],
    }
}

fn sample_role(name: &str, base: &Path, bin: &Path) -> team::Role {
    team::Role {
        role: name.into(),
        cwd: base.to_path_buf(),
        agent: AgentKind::Codex,
        agent_executable: bin.to_path_buf(),
        agent_version: None,
        agent_args: Vec::new(),
        initial_prompt: None,
        message_constraint: None,
        tool_policy: None,
        host_placement: None,
        opencode: None,
        label: None,
        trust_cwd: false,
        auto_compact_override: None,
        workspace_mode: crewmoor::config::WorkspaceMode::ReadWrite,
    }
}

#[test]
fn team_stop_orders_workers_before_dispatcher_and_skips_cleanup_on_stop_failure() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("bin"));
    let team_dir = base.join("teams/alpha");
    fs::create_dir_all(team_dir.join("roles/lead/launch")).unwrap();
    fs::create_dir_all(team_dir.join("roles/worker/launch")).unwrap();

    let sock = base.join("host.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let mut t = sample_core_team(&base, &bin, "alpha");
    t.runtime = Runtime::Tui;
    t.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
        host: Some(Host {
            socket: sock.clone(),
            server_version: "0.9.5".into(),
            workspace_id: None,
        }),
        workspace_label: None,
    });
    t.roles[1].agent = AgentKind::Antigravity;
    fs::write(team_dir.join("team.json"), serde_json::to_vec(&t).unwrap()).unwrap();

    let reg = &t.feedback_registry;
    let ctx = feedback::register(
        reg,
        feedback::Registration {
            team: "alpha".into(),
            role: "worker".into(),
            task: "task-140".into(),
            cwd: base.clone(),
            agent: AgentKind::Antigravity,
            agent_version: None,
            evidence: t.evidence.clone(),
            native_session_id: Some("conv-w".into()),
        },
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/worker/context.json"),
        serde_json::to_vec(&ctx).unwrap(),
    )
    .unwrap();
    let tickets = reg.join(message::antigravity::TICKET_DIRECTORY);
    fs::create_dir_all(&tickets).unwrap();
    fs::set_permissions(&tickets, fs::Permissions::from_mode(0o700)).unwrap();
    let pending = tickets.join(format!("{}.pending", "a".repeat(32)));
    fs::write(
        &pending,
        serde_json::to_vec(&json!({
            "recipient_instance": ctx.instance,
            "expected_conversation_id": "conv-w",
            "message_id": "m1",
            "envelope": "e",
            "created_ms": 1,
            "expires_ms": u64::MAX
        }))
        .unwrap(),
    )
    .unwrap();

    write_observed_record(&base, &sock, &team_dir, "lead");
    write_observed_record(&base, &sock, &team_dir, "worker");

    let mut order = Vec::new();
    let err = team::stop(&team_dir, &mut |root| {
        let role = root
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        order.push(role.to_owned());
        Err("simulated stop failure".into())
    })
    .unwrap_err()
    .to_string();
    assert!(err.contains("incomplete"), "{err}");
    assert_eq!(order, vec!["worker", "lead"]);
    assert!(
        pending.exists(),
        "irreversible Antigravity ticket revocation must NOT run when stop fails"
    );
}

fn write_observed_record(base: &Path, sock: &Path, team_dir: &Path, role: &str) {
    let mut cfg = sample_tui_config(base, sock);
    cfg.role = role.into();
    let root = team::launch_root(team_dir, role);
    fs::remove_dir_all(&root).ok();
    let mut rec = Record::prepare(cfg, &root).unwrap();
    rec.phase = Phase::Observed;
    rec.save().unwrap();
}

#[test]
fn team_tabs_rejects_non_terminal_node_and_reports_shared_role_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("bin"));
    let sock = base.join("core.sock");
    let app_target = base.join("app.toml");
    fs::write(
        &app_target,
        format!(
            "session = \"default\"\nsocket = \"{}\"\ncore_id = \"c1\"\nmachine = \"m\"\n",
            sock.display()
        ),
    )
    .unwrap();
    let team_dir = base.join("teams/tabteam");
    fs::create_dir_all(team_dir.join("roles")).unwrap();
    let mut t = sample_core_team(&base, &bin, "tabteam");
    t.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
        app_target: Some(app_target.clone()),
    });
    fs::write(team_dir.join("team.json"), serde_json::to_vec(&t).unwrap()).unwrap();
    write_core_tab_record(
        &base,
        &bin,
        &app_target,
        &team_dir,
        "lead",
        "term-1",
        "tb-1",
    );
    write_core_tab_record(
        &base,
        &bin,
        &app_target,
        &team_dir,
        "worker",
        "term-2",
        "tb-2",
    );

    let doc = json!({
        "version": 1,
        "value": {
            "spaces": [{
                "id": "sp-1",
                "tabs": [
                    {
                        "id": "tb-1",
                        "name": "orig-1",
                        "root": {
                            "children": [
                                {"content": {"terminal": "term-1"}},
                                {"content": {"editor": "notes.md"}}
                            ]
                        }
                    },
                    {
                        "id": "tb-2",
                        "name": "orig-2",
                        "root": {"content": {"terminal": "term-2"}}
                    }
                ]
            }]
        }
    });
    let res = team::rename_tabs(&team_dir, &mut |method, _| match method {
        "server.status" => Ok(json!({"core": {"id": "c1"}})),
        "doc.get" => Ok(doc.clone()),
        "doc.set" => Ok(json!({"version": 2})),
        _ => Err("unexpected".into()),
    })
    .unwrap();
    assert_eq!(res["roles"][0]["status"], "shared-tab-skipped");
    assert_eq!(res["roles"][1]["status"], "renamed");
}

fn write_core_tab_record(
    base: &Path,
    bin: &Path,
    app_target: &Path,
    team_dir: &Path,
    role: &str,
    handle: &str,
    tab_id: &str,
) {
    let mut app = crewmoor::app::Binding::load(app_target, &Runtime::Core).unwrap();
    app.space_id = Some("sp-1".into());
    app.tab_id = Some(tab_id.into());
    let mut cfg = sample_tui_config(base, &base.join("core.sock"));
    cfg.team = "tabteam".into();
    cfg.role = role.into();
    cfg.runtime = Runtime::Core;
    cfg.runtime_binary = bin.to_path_buf();
    cfg.agent_executable = bin.to_path_buf();
    cfg.host_spec = Some(crewmoor::host::spec::HostConfig::HerdrCore {
        app: Some(app),
        app_target: None,
        team_project: None,
    });
    cfg.store = team_dir.join("roles").join(role);
    let root = team::launch_root(team_dir, role);
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    let mut rec = Record::prepare(cfg, &root).unwrap();
    rec.phase = Phase::Observed;
    rec.handle = Some(handle.into());
    rec.save().unwrap();
}

#[test]
fn receipt_timeline_is_monotonic_and_preserves_orphan_replies() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let binding_path = base.join("binding.json");
    let binding = sample_binding(&base);
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();

    // 1. Accepted then RejectedBeforeSubmit -> had_accepted stays true, business_completion == unknown.
    let log = message::receipt_log_path(&binding_path).unwrap();
    let lines = [
        json!({
            "recorded_ms": 100,
            "team": "alpha",
            "dispatcher_instance": "disp-1",
            "worker_instance": "work-1",
            "id": "m-mono",
            "from": "lead",
            "to": "worker",
            "delivery": "channel_accepted",
            "transport": "accepted"
        }),
        json!({
            "recorded_ms": 200,
            "team": "alpha",
            "dispatcher_instance": "disp-1",
            "worker_instance": "work-1",
            "id": "m-mono",
            "from": "lead",
            "to": "worker",
            "delivery": "rejected_before_submit",
            "failure_kind": "session_changed"
        }),
        json!({
            "recorded_ms": 300,
            "team": "alpha",
            "dispatcher_instance": "disp-1",
            "worker_instance": "work-1",
            "id": "reply-orphan-1",
            "from": "worker",
            "to": "lead",
            "reply_to": "m-missing-origin",
            "delivery": "channel_accepted",
            "transport": "accepted"
        }),
    ];
    let body = lines
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&log, body).unwrap();

    let mono = message::query(&binding_path, &binding, "m-mono").unwrap();
    assert!(mono.delivery.had_accepted);
    assert_eq!(mono.business_completion, "unknown");

    let orphan = message::query(&binding_path, &binding, "m-missing-origin").unwrap();
    assert_eq!(orphan.delivery.status, "no_record");
    assert_eq!(orphan.reply.status, "found");
    assert_eq!(orphan.reply.count, 1);
    assert_eq!(orphan.reply.replies[0].id, "reply-orphan-1");
    assert_eq!(orphan.business_completion, "unknown");
}

fn sample_binding(base: &Path) -> Binding {
    let reg = base.join("reg");
    let mk_member = |role: &str, inst: &str, handle: &str| message::Member {
        context: feedback::Context {
            instance: inst.into(),
            registration: feedback::Registration {
                team: "alpha".into(),
                role: role.into(),
                task: "t1".into(),
                cwd: base.to_path_buf(),
                agent: AgentKind::Codex,
                agent_version: None,
                evidence: feedback::Evidence::Synthetic,
                native_session_id: Some("s1".into()),
            },
        },
        handle: handle.into(),
        host_member: crewmoor::host::spec::HostMemberState::HerdrTui {
            terminal_id: None,
            workspace_id: None,
            process: None,
        },
        native_session: Some("s1".into()),
        opencode: None,
    };
    let disp = mk_member("lead", "disp-1", "p-disp");
    let work = mk_member("worker", "work-1", "p-work");
    let peer = |m: &message::Member| message::Peer {
        instance: m.context.instance.clone(),
        handle: m.handle.clone(),
        agent_executable: None,
        launch: None,
    };
    Binding {
        schema_version: Some(crewmoor::config::CURRENT_SCHEMA_VERSION),
        team: "alpha".into(),
        host_binding: crewmoor::host::spec::HostBindingState::HerdrTui {
            socket_device: 0,
            socket_inode: 0,
        },
        config: message::Config {
            runtime: Runtime::Tui,
            host_spec: Some(crewmoor::host::spec::HostMessageConfig::HerdrTui {}),
            runtime_binary: base.join("herdr"),
            socket: base.join("s.sock"),
            feedback_registry: reg,
            team_config: None,
            worker_constraint: None,
            dispatcher: peer(&disp),
            worker: peer(&work),
        },
        dispatcher: disp,
        worker: work,
        remote: None,
    }
}

struct CountingTransport {
    calls: Cell<usize>,
}
impl Transport for CountingTransport {
    fn call(&self, _: &message::Config, _: &[String]) -> crewmoor::Result<Value> {
        self.calls.set(self.calls.get() + 1);
        Err("simulated forward failure".into())
    }
}

#[test]
fn feedback_halt_storm_suppressed_after_session_rejected_flag() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let reg = base.join("reg");
    let binding_path = base.join("binding.json");
    let mut binding = sample_binding(&base);
    binding.config.feedback_registry = reg.clone();
    let work_ctx = feedback::register(&reg, binding.worker.context.registration.clone()).unwrap();
    binding.worker.context = work_ctx.clone();
    binding.config.worker.instance = work_ctx.instance.clone();
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    feedback::write_binding_ref(&reg, &work_ctx.instance, &binding_path).unwrap();

    let transport = CountingTransport {
        calls: Cell::new(0),
    };
    let mismatch_event = |n: u32| {
        serde_json::to_vec(&json!({
            "session_id": format!("new-sess-{n}"),
            "cwd": base,
            "hook_event_name": "Stop"
        }))
        .unwrap()
    };

    // First mismatched event sets session-rejected.flag and attempts one halt forward.
    let _ = feedback::process_hook_event(
        "codex",
        &reg,
        &work_ctx.instance,
        &mismatch_event(1),
        &transport,
    );
    let first_calls = transport.calls.get();

    // Repeat mismatched events log locally but NEVER trigger another halt forward.
    for n in 2..=5 {
        let out = feedback::process_hook_event(
            "codex",
            &reg,
            &work_ctx.instance,
            &mismatch_event(n),
            &transport,
        );
        assert!(!out.recorded);
        assert!(out.forward_error.is_none());
    }
    assert_eq!(
        transport.calls.get(),
        first_calls,
        "session-rejected.flag must suppress repeat halt forwards"
    );
    let shown = feedback::show(&reg, &work_ctx.instance).unwrap();
    let rejected_count = shown["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["source"] == feedback::REJECTED)
        .count();
    assert_eq!(
        rejected_count, 5,
        "all repeat rejections stay logged locally"
    );
}

#[test]
fn compact_failure_classification_and_send_outcome_bijection() {
    for kind in [
        CompactErrorKind::NotStarted,
        CompactErrorKind::StateMismatch,
        CompactErrorKind::Blocked,
        CompactErrorKind::TerminalNotFound,
        CompactErrorKind::SpawnError,
        CompactErrorKind::CoreTimeoutConfigError,
    ] {
        assert_eq!(
            dl::classify_compact_failure(kind),
            CompactFailureClass::PreWriteRefused
        );
    }
    assert_eq!(
        dl::classify_compact_failure(CompactErrorKind::PostWriteError),
        CompactFailureClass::Unconfirmed
    );
    let msg = Message {
        id: "m-biject".into(),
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
    let unconf = message::format_send_error(&msg, "failed; do not automatically resend");
    assert!(unconf.contains("结果未确认"), "{unconf}");
    let mapped = dm::map_send_outcome(SendOutcome::UnconfirmedHookRefused);
    assert_eq!(
        dm::cli_display_to_receipt_category(mapped.cli_display),
        mapped.receipt_category
    );
    let s1 = dm::timeline_step(dm::timeline_init(), ReceiptStatus::ChannelAccepted);
    let s2 = dm::timeline_step(s1, ReceiptStatus::Unconfirmed);
    assert!(s2.had_accepted);
    assert!(s2.had_unconfirmed);
    let _ = Native;
}

#[test]
fn team_status_missing_launch_handle_never_reports_binding_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("bin"));
    let sock = base.join("host.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let team_dir = base.join("teams/alpha");
    fs::create_dir_all(team_dir.join("roles/lead")).unwrap();
    fs::create_dir_all(team_dir.join("roles/worker")).unwrap();

    let mut t = sample_core_team(&base, &bin, "alpha");
    t.runtime = Runtime::Tui;
    t.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
        host: Some(Host {
            socket: sock.clone(),
            server_version: "0.9.5".into(),
            workspace_id: None,
        }),
        workspace_label: None,
    });
    fs::write(team_dir.join("team.json"), serde_json::to_vec(&t).unwrap()).unwrap();

    let disp_ctx = register_role(&t, &base, "lead", "s-lead");
    let work_ctx = register_role(&t, &base, "worker", "s-work");
    fs::write(
        team_dir.join("roles/lead/context.json"),
        serde_json::to_vec(&disp_ctx).unwrap(),
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/worker/context.json"),
        serde_json::to_vec(&work_ctx).unwrap(),
    )
    .unwrap();

    let mut binding = sample_binding(&base);
    binding.config.feedback_registry = t.feedback_registry.clone();
    binding.config.socket = sock;
    binding.config.team_config = Some(team_dir.join("team.json"));
    binding.dispatcher.context = disp_ctx;
    binding.worker.context = work_ctx.clone();
    binding.config.dispatcher.instance = binding.dispatcher.context.instance.clone();
    binding.config.worker.instance = binding.worker.context.instance.clone();
    let binding_path = team_dir.join("roles/worker/binding.json");
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    feedback::write_binding_ref(&t.feedback_registry, &work_ctx.instance, &binding_path).unwrap();

    // Neither lead nor worker has a launch record (launch.handle == None): MUST NOT be Consistent!
    let status = team::status(&team_dir).unwrap();
    assert_eq!(status.roles[1].launch.handle, None);
    assert_ne!(status.roles[1].binding.status, "consistent");
    assert_eq!(status.roles[1].binding.status, "conflict");
}

fn register_role(t: &team::Team, base: &Path, role: &str, sess: &str) -> feedback::Context {
    feedback::register(
        &t.feedback_registry,
        feedback::Registration {
            team: t.team.clone(),
            role: role.into(),
            task: t.task.clone(),
            cwd: base.to_path_buf(),
            agent: AgentKind::Codex,
            agent_version: None,
            evidence: t.evidence.clone(),
            native_session_id: Some(sess.into()),
        },
    )
    .unwrap()
}

#[test]
fn antigravity_mixed_batch_isolates_mismatched_and_claims_valid_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let reg = base.join("reg");
    let ctx = feedback::register(
        &reg,
        feedback::Registration {
            team: "alpha".into(),
            role: "worker".into(),
            task: "t1".into(),
            cwd: base,
            agent: AgentKind::Antigravity,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some("conv-valid".into()),
        },
    )
    .unwrap();
    let tickets = reg.join(message::antigravity::TICKET_DIRECTORY);
    fs::create_dir_all(&tickets).unwrap();
    fs::set_permissions(&tickets, fs::Permissions::from_mode(0o700)).unwrap();

    let good_tok = "1".repeat(32);
    let bad_tok = "2".repeat(32);
    write_pending_ticket(
        &tickets,
        &good_tok,
        &ctx.instance,
        "conv-valid",
        "good-body",
    );
    write_pending_ticket(&tickets, &bad_tok, &ctx.instance, "conv-other", "bad-body");

    let hook_input = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-valid",
        "rootConversationId": "conv-valid",
        "lastUserInput": format!("CM-{good_tok}\nCM-{bad_tok}")
    });
    let out = run_agy_hook(&reg, &ctx.instance, &hook_input);
    assert!(out.get("terminationBehavior").is_none(), "{out}");
    assert_eq!(out["injectSteps"][0]["userMessage"], "good-body");
    assert!(tickets.join(format!("{good_tok}.injected")).exists());
    assert!(tickets.join(format!("{bad_tok}.refused")).exists());
}

fn write_pending_ticket(dir: &Path, tok: &str, inst: &str, conv: &str, body: &str) {
    let payload = json!({
        "sender_instance": "disp-1",
        "recipient_instance": inst,
        "expected_conversation_id": conv,
        "message_id": format!("m-{tok}"),
        "envelope": body,
        "created_ms": 1,
        "expires_ms": u64::MAX
    });
    fs::write(
        dir.join(format!("{tok}.pending")),
        serde_json::to_vec(&payload).unwrap(),
    )
    .unwrap();
}

fn run_agy_hook(reg: &Path, instance: &str, input: &Value) -> Value {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args([
            "feedback",
            "hook",
            "antigravity",
            reg.to_str().unwrap(),
            "--deliver",
        ])
        .env(feedback::INSTANCE_ENV, instance)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(input).unwrap())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn antigravity_expired_orphan_ticket_reconciles_despite_stale_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("s.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let sock_meta = fs::metadata(&sock).unwrap();
    let reg = base.join("reg");
    let disp_ctx = register_agy(&reg, &base, "lead", "conv-disp");
    let work_ctx = register_agy(&reg, &base, "worker", "conv-work");
    let mut binding = sample_binding(&base);
    use std::os::unix::fs::MetadataExt;
    binding.host_binding = crewmoor::host::spec::HostBindingState::HerdrTui {
        socket_device: sock_meta.dev(),
        socket_inode: sock_meta.ino(),
    };
    binding.config.socket = sock;
    binding.config.feedback_registry = reg.clone();
    binding.dispatcher.context = disp_ctx.clone();
    binding.worker.context = work_ctx.clone();
    binding.dispatcher.native_session = Some("conv-disp".into());
    binding.worker.native_session = Some("conv-work".into());
    binding.config.dispatcher.instance = disp_ctx.instance.clone();
    binding.config.worker.instance = work_ctx.instance.clone();

    let binding_path = base.join("binding.json");
    fs::write(&binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    let tickets = reg.join(message::antigravity::TICKET_DIRECTORY);
    fs::create_dir_all(&tickets).unwrap();
    fs::set_permissions(&tickets, fs::Permissions::from_mode(0o700)).unwrap();
    let tok = "c".repeat(32);
    let pending_path = tickets.join(format!("{tok}.pending"));
    fs::write(
        &pending_path,
        serde_json::to_vec(&json!({
            "sender_instance": disp_ctx.instance,
            "recipient_instance": work_ctx.instance,
            "expected_conversation_id": "conv-work",
            "message_id": "expired-orphan-1",
            "envelope": "body",
            "created_ms": 1,
            "expires_ms": 2
        }))
        .unwrap(),
    )
    .unwrap();
    // Plant a stuck future agy-invocation.json that would otherwise permanently lock reconcile.
    let inv_path = reg
        .join("instances")
        .join(&work_ctx.instance)
        .join("agy-invocation.json");
    fs::write(
        inv_path,
        serde_json::to_vec(&json!({"conversation_id": "conv-work", "received_ms": u64::MAX}))
            .unwrap(),
    )
    .unwrap();

    let report = message::reconcile(&binding_path, &binding, "expired-orphan-1", &Native).unwrap();
    assert_eq!(report.terminal_state, "expired");
    assert!(!pending_path.exists());
}

fn register_agy(reg: &Path, base: &Path, role: &str, conv: &str) -> feedback::Context {
    feedback::register(
        reg,
        feedback::Registration {
            team: "alpha".into(),
            role: role.into(),
            task: "t1".into(),
            cwd: base.to_path_buf(),
            agent: AgentKind::Antigravity,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some(conv.into()),
        },
    )
    .unwrap()
}

#[test]
fn schema_version_accepts_legacy_v1_and_v2_and_rejects_zero_or_future_versions() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let sock = base.join("host.sock");

    let mut cfg = sample_tui_config(&base, &sock);
    assert!(cfg.validate().is_ok());
    cfg.schema_version = Some(1);
    assert!(cfg.validate().is_ok());
    cfg.schema_version = Some(crewmoor::config::CURRENT_SCHEMA_VERSION);
    assert!(cfg.validate().is_ok());
    for bad in [0, crewmoor::config::CURRENT_SCHEMA_VERSION + 1, 99] {
        cfg.schema_version = Some(bad);
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("schema_version"), "{err}");
    }

    let bin = make_exec(&base.join("team-bin"));
    let mut team = sample_core_team(&base, &bin, "alpha");
    assert!(team.validate().is_ok());
    team.schema_version = Some(1);
    assert!(team.validate().is_ok());
    team.schema_version = Some(crewmoor::config::CURRENT_SCHEMA_VERSION);
    assert!(team.validate().is_ok());
    team.schema_version = Some(crewmoor::config::CURRENT_SCHEMA_VERSION + 1);
    assert!(team.validate().is_err());

    // Record::prepare stamps CURRENT_SCHEMA_VERSION (2); Record::load accepts v2, rejects >2.
    cfg.schema_version = None;
    let launch_dir = base.join("launch");
    let rec = Record::prepare(cfg, &launch_dir).unwrap();
    assert_eq!(
        rec.schema_version,
        Some(crewmoor::config::CURRENT_SCHEMA_VERSION)
    );
    assert!(Record::load(&launch_dir).is_ok());

    let rec_path = launch_dir.join("record.json");
    let mut raw: Value = serde_json::from_slice(&fs::read(&rec_path).unwrap()).unwrap();
    raw["schema_version"] = json!(crewmoor::config::CURRENT_SCHEMA_VERSION + 1);
    fs::write(&rec_path, serde_json::to_vec(&raw).unwrap()).unwrap();
    let err = Record::load(&launch_dir).unwrap_err().to_string();
    assert!(err.contains("schema_version"), "{err}");

    raw["schema_version"] = json!(0);
    fs::write(&rec_path, serde_json::to_vec(&raw).unwrap()).unwrap();
    let err0 = Record::load(&launch_dir).unwrap_err().to_string();
    assert!(err0.contains("schema_version"), "{err0}");
}
