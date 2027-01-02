//! Schema v2 + strict v1 golden-fixture compatibility and HostAdapter tests (Issue #153).

use crewmoor::{
    config::{AgentKind, CURRENT_SCHEMA_VERSION, Config, Runtime},
    decisions::capability_matrix::{
        ContextMeter, EndpointIdentity, IdleGate, IntakeIdempotency, SessionIntegrity,
        ToolPolicyHost,
    },
    feedback,
    host::{
        HostAdapter,
        spec::{
            HostBindingState, HostConfig, HostMemberState, HostMessageConfig, HostRecordState,
            HostTeamConfig, RoleHostPlacement,
        },
    },
    message::Binding,
    record::Record,
    team::Team,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::Command,
};

const FIXTURE: &str = env!("CARGO_BIN_EXE_transport-fixture");

fn make_exec(path: &Path) -> PathBuf {
    fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_path_buf()
}

fn v1_config_tui(base: &Path, bin: &Path, sock: &Path, version: Option<u32>) -> Value {
    let mut doc = json!({
        "team": "alpha",
        "role": "worker",
        "runtime": "tui",
        "cwd": base,
        "store": base.join("store"),
        "runtime_binary": bin,
        "runtime_version": "herdr 0.9.5",
        "agent": "codex",
        "agent_executable": bin,
        "agent_args": ["--no-alt-screen"],
        "host": {"socket": sock, "server_version": "0.9.5", "workspace_id": "w9"},
        "workspace_label": "Alpha Team",
        "team_workspace": "w9"
    });
    if let Some(v) = version {
        doc["schema_version"] = json!(v);
    }
    doc
}

fn v1_config_core(base: &Path, bin: &Path, app_target: &Path, version: Option<u32>) -> Value {
    let mut doc = json!({
        "team": "alpha",
        "role": "worker",
        "runtime": "core",
        "cwd": base,
        "store": base.join("store"),
        "runtime_binary": bin,
        "runtime_version": "hc 0.1.23",
        "agent": "antigravity",
        "agent_executable": bin,
        "app_target": app_target
    });
    if let Some(v) = version {
        doc["schema_version"] = json!(v);
    }
    doc
}

fn v1_team_json(base: &Path, bin: &Path, sock: &Path, reg: &Path, version: Option<u32>) -> Value {
    let mut doc = json!({
        "team": "alpha",
        "task": "issue-153",
        "runtime": "tui",
        "runtime_binary": bin,
        "runtime_version": "herdr 0.9.5",
        "host": {"socket": sock, "server_version": "0.9.5"},
        "feedback_registry": reg,
        "evidence": "synthetic",
        "dispatcher": "lead",
        "workspace_label": "Legacy Alpha",
        "roles": [
            {
                "role": "lead",
                "cwd": base,
                "agent": "codex",
                "agent_executable": bin,
                "agent_args": []
            },
            {
                "role": "worker",
                "cwd": base,
                "agent": "codex",
                "agent_executable": bin,
                "agent_args": []
            }
        ]
    });
    if let Some(v) = version {
        doc["schema_version"] = json!(v);
    }
    doc
}

struct V1Paths<'a> {
    base: &'a Path,
    bin: &'a Path,
    sock: &'a Path,
    reg: &'a Path,
}

fn v1_record_json(
    p: &V1Paths<'_>,
    role: &str,
    inst: &str,
    handle: &str,
    version: Option<u32>,
) -> Value {
    let mut cfg = v1_config_tui(p.base, p.bin, p.sock, version);
    cfg["role"] = json!(role);
    cfg["feedback_registry"] = json!(p.reg);
    cfg["feedback_instance"] = json!(inst);
    let mut doc = json!({
        "crewmoor_version": "0.1.0",
        "config": cfg,
        "owner": format!("owner-{role}"),
        "session": "host",
        "root": p.base.join(format!("teams/alpha/roles/{role}/launch")),
        "phase": "stopped",
        "container_id": p.sock.display().to_string(),
        "server": null,
        "socket_inode": 42,
        "handle": handle,
        "terminal_id": format!("term-{role}"),
        "workspace_id": "w9",
        "tab_id": format!("w9:t-{role}"),
        "workspace_owned": false,
        "created_ms": 1000,
        "agent_process": null,
        "terminal_process": null,
        "core_holders": null,
        "ending_process": null,
        "accepted": true,
        "request_issued": true,
        "request_error": null,
        "native_name": format!("alpha-{role}"),
        "process_verified": false,
        "agent_status": "unknown",
        "server_owned": false,
        "binding_scope": "workspace",
        "app_terminal": null,
        "project": null
    });
    if let Some(v) = version {
        doc["schema_version"] = json!(v);
    }
    doc
}

fn v1_binding_json(
    bin: &Path,
    sock: &Path,
    reg: &Path,
    disp: &feedback::Context,
    work: &feedback::Context,
    version: Option<u32>,
) -> Value {
    let mut doc = json!({
        "team": "alpha",
        "socket_device": 7,
        "socket_inode": 42,
        "config": {
            "runtime": "tui",
            "runtime_binary": bin,
            "socket": sock,
            "feedback_registry": reg,
            "dispatcher": {"instance": disp.instance, "handle": "w9:p-lead"},
            "worker": {"instance": work.instance, "handle": "w9:p-worker"}
        },
        "dispatcher": {
            "context": disp,
            "handle": "w9:p-lead",
            "terminal_id": "term-lead",
            "workspace_id": "w9",
            "native_session": "s-lead"
        },
        "worker": {
            "context": work,
            "handle": "w9:p-worker",
            "terminal_id": "term-worker",
            "workspace_id": "w9",
            "native_session": "s-worker"
        }
    });
    if let Some(v) = version {
        doc["schema_version"] = json!(v);
    }
    doc
}

#[test]
fn golden_v1_fixtures_deserialize_into_v2_models_and_upgrade_on_serialize() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("bin"));
    let sock = base.join("host.sock");
    let app_target = base.join("app.toml");
    let reg = base.join("reg");

    assert_v1_config_compat(&base, &bin, &sock, &app_target);
    assert_v1_team_compat(&base, &bin, &sock, &reg);
    assert_v1_record_and_binding_compat(&base, &bin, &sock, &reg);
}

fn assert_v1_config_compat(base: &Path, bin: &Path, sock: &Path, app_target: &Path) {
    for ver in [None, Some(1)] {
        let tui: Config = serde_json::from_value(v1_config_tui(base, bin, sock, ver)).unwrap();
        assert_eq!(tui.schema_version, ver);
        assert_eq!(tui.tui_host().unwrap().socket, sock);
        assert_eq!(tui.tui_workspace_label(), Some("Alpha Team"));
        assert_eq!(tui.tui_team_workspace(), Some("w9"));
        let wire = serde_json::to_value(&tui).unwrap();
        assert_eq!(wire["schema_version"], CURRENT_SCHEMA_VERSION);
        assert_eq!(wire["host_spec"]["kind"], "herdr_tui");
        assert!(wire.get("host").is_none());

        let core: Config =
            serde_json::from_value(v1_config_core(base, bin, app_target, ver)).unwrap();
        assert_eq!(core.core_app_target(), Some(&app_target.to_path_buf()));
        let core_wire = serde_json::to_value(&core).unwrap();
        assert_eq!(core_wire["schema_version"], CURRENT_SCHEMA_VERSION);
        assert_eq!(core_wire["host_spec"]["kind"], "herdr_core");
    }
}

fn assert_v1_team_compat(base: &Path, bin: &Path, sock: &Path, reg: &Path) {
    for ver in [None, Some(1)] {
        let team: Team = serde_json::from_value(v1_team_json(base, bin, sock, reg, ver)).unwrap();
        assert_eq!(team.schema_version, ver);
        assert_eq!(team.tui_host().unwrap().socket, sock);
        assert_eq!(team.tui_workspace_label(), Some("Legacy Alpha"));
        let wire = serde_json::to_value(&team).unwrap();
        assert_eq!(wire["schema_version"], CURRENT_SCHEMA_VERSION);
        assert_eq!(wire["host_spec"]["kind"], "herdr_tui");
        assert!(wire.get("host").is_none());
    }
    let flat_toml = format!(
        r#"team = "classic"
task = "t1"
runtime = "core"
runtime_binary = "{bin}"
runtime_version = "hc 0.1.23"
app_target = "{base}/app.toml"
feedback_registry = "{reg}"
evidence = "synthetic"
dispatcher = "lead"
[[roles]]
role = "lead"
cwd = "{base}"
agent = "claude"
agent_executable = "{bin}"
tab_id = "tb-1"
[[roles]]
role = "worker"
cwd = "{base}"
agent = "codex"
agent_executable = "{bin}"
"#,
        bin = bin.display(),
        base = base.display(),
        reg = reg.display()
    );
    let parsed: Team = toml::from_str(&flat_toml).unwrap();
    assert_eq!(parsed.core_app_target(), Some(&base.join("app.toml")));
    assert_eq!(parsed.roles[0].core_tab_id(), Some("tb-1"));
    assert_eq!(parsed.roles[1].core_tab_id(), None);
    let v2_toml = toml::to_string(&parsed).unwrap();
    assert!(v2_toml.contains("schema_version = 2"), "{v2_toml}");
    let reparsed: Team = toml::from_str(&v2_toml).unwrap();
    assert_eq!(reparsed.schema_version, Some(CURRENT_SCHEMA_VERSION));
    assert_eq!(reparsed.roles[0].core_tab_id(), Some("tb-1"));
}

fn assert_v1_record_and_binding_compat(base: &Path, bin: &Path, sock: &Path, reg: &Path) {
    let paths = V1Paths {
        base,
        bin,
        sock,
        reg,
    };
    let disp = register(reg, base, "lead", "s-lead");
    let work = register(reg, base, "worker", "s-worker");
    for ver in [None, Some(1)] {
        let rec: Record = serde_json::from_value(v1_record_json(
            &paths,
            "worker",
            &work.instance,
            "w9:p-worker",
            ver,
        ))
        .unwrap();
        assert_eq!(rec.schema_version, ver);
        assert_eq!(rec.socket_inode(), Some(42));
        assert_eq!(rec.tui_workspace_id(), Some("w9"));
        assert_eq!(rec.tui_tab_id(), Some("w9:t-worker"));
        assert_eq!(rec.tui_workspace_owned(), Some(false));
        let rec_wire = serde_json::to_value(&rec).unwrap();
        assert_eq!(rec_wire["schema_version"], CURRENT_SCHEMA_VERSION);
        assert_eq!(rec_wire["host_state"]["kind"], "herdr_tui");
        assert!(rec_wire.get("workspace_id").is_none());

        let bind: Binding =
            serde_json::from_value(v1_binding_json(bin, sock, reg, &disp, &work, ver)).unwrap();
        assert_eq!(bind.schema_version, ver);
        assert_eq!(bind.host_binding.socket_id(), (7, 42));
        assert_eq!(bind.worker.tui_terminal_id(), Some("term-worker"));
        assert_eq!(bind.worker.tui_workspace_id(), Some("w9"));
        let bind_wire = serde_json::to_value(&bind).unwrap();
        assert_eq!(bind_wire["schema_version"], CURRENT_SCHEMA_VERSION);
        assert_eq!(bind_wire["host_binding"]["kind"], "herdr_tui");
        assert_eq!(bind_wire["worker"]["host_member"]["kind"], "herdr_tui");
        assert!(bind_wire.get("socket_inode").is_none());
    }
}

#[test]
fn fail_closed_on_invalid_versions_unknown_fields_and_mixed_v1_v2_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("bin"));
    let sock = base.join("host.sock");
    let reg = base.join("reg");
    let disp = register(&reg, &base, "lead", "s-lead");
    let work = register(&reg, &base, "worker", "s-worker");

    let paths = V1Paths {
        base: &base,
        bin: &bin,
        sock: &sock,
        reg: &reg,
    };
    for bad_ver in [0, CURRENT_SCHEMA_VERSION + 1, 99] {
        let cfg = v1_config_tui(&base, &bin, &sock, Some(bad_ver));
        assert!(serde_json::from_value::<Config>(cfg).is_err());

        let team = v1_team_json(&base, &bin, &sock, &reg, Some(bad_ver));
        assert!(serde_json::from_value::<Team>(team).is_err());

        let rec = v1_record_json(&paths, "worker", &work.instance, "w9:p1", Some(bad_ver));
        assert!(serde_json::from_value::<Record>(rec).is_err());

        let bind = v1_binding_json(&bin, &sock, &reg, &disp, &work, Some(bad_ver));
        assert!(serde_json::from_value::<Binding>(bind).is_err());
    }

    // Strict deny_unknown_fields in v1 and cross-version field mixing fail closed.
    let mut bad_v1_cfg = v1_config_tui(&base, &bin, &sock, Some(1));
    bad_v1_cfg["unknown_field"] = json!(true);
    assert!(serde_json::from_value::<Config>(bad_v1_cfg).is_err());

    let mut mixed_v1_cfg = v1_config_tui(&base, &bin, &sock, Some(1));
    mixed_v1_cfg["host_spec"] = json!({"kind": "herdr_tui"});
    assert!(serde_json::from_value::<Config>(mixed_v1_cfg).is_err());

    let valid_v2_cfg = serde_json::to_value(
        serde_json::from_value::<Config>(v1_config_tui(&base, &bin, &sock, Some(1))).unwrap(),
    )
    .unwrap();
    let mut mixed_v2_cfg = valid_v2_cfg;
    mixed_v2_cfg["workspace_label"] = json!("flat-not-allowed-in-v2");
    assert!(serde_json::from_value::<Config>(mixed_v2_cfg).is_err());

    let mut bad_v1_bind = v1_binding_json(&bin, &sock, &reg, &disp, &work, Some(1));
    bad_v1_bind["invented"] = json!(1);
    assert!(serde_json::from_value::<Binding>(bad_v1_bind).is_err());

    let valid_v2_bind = serde_json::to_value(
        serde_json::from_value::<Binding>(v1_binding_json(
            &bin,
            &sock,
            &reg,
            &disp,
            &work,
            Some(1),
        ))
        .unwrap(),
    )
    .unwrap();
    let mut mixed_v2_bind = valid_v2_bind;
    mixed_v2_bind["socket_inode"] = json!(99);
    assert!(serde_json::from_value::<Binding>(mixed_v2_bind).is_err());

    assert_v2_runtime_enum_mismatch_rejected(&base, &bin, &sock, &reg, &disp, &work);
}

fn assert_v2_runtime_enum_mismatch_rejected(
    base: &Path,
    bin: &Path,
    sock: &Path,
    reg: &Path,
    disp: &feedback::Context,
    work: &feedback::Context,
) {
    let paths = V1Paths {
        base,
        bin,
        sock,
        reg,
    };
    let rec_v2 = serde_json::to_value(
        serde_json::from_value::<Record>(v1_record_json(
            &paths,
            "worker",
            &work.instance,
            "w9:p1",
            Some(1),
        ))
        .unwrap(),
    )
    .unwrap();
    let mut bad_rec_state = rec_v2.clone();
    bad_rec_state["host_state"] = json!({"kind": "herdr_core"});
    let err = serde_json::from_value::<Record>(bad_rec_state)
        .unwrap_err()
        .to_string();
    assert!(err.contains("host_state"), "{err}");

    let mut bad_rec_cfg = rec_v2;
    bad_rec_cfg["config"]["host_spec"] = json!({"kind": "herdr_core"});
    let err = serde_json::from_value::<Record>(bad_rec_cfg)
        .unwrap_err()
        .to_string();
    assert!(err.contains("host_spec"), "{err}");

    let bind_v2 = serde_json::to_value(
        serde_json::from_value::<Binding>(v1_binding_json(bin, sock, reg, disp, work, Some(1)))
            .unwrap(),
    )
    .unwrap();
    for (label, mutate) in [
        (
            "host_binding",
            (|doc: &mut Value| {
                doc["host_binding"] =
                    json!({"kind": "herdr_core", "socket_device": 7, "socket_inode": 42});
            }) as fn(&mut Value),
        ),
        ("host_spec", |doc: &mut Value| {
            doc["config"]["host_spec"] = json!({"kind": "herdr_core"});
        }),
        ("dispatcher", |doc: &mut Value| {
            doc["dispatcher"]["host_member"] = json!({"kind": "herdr_core"});
        }),
        ("worker", |doc: &mut Value| {
            doc["worker"]["host_member"] = json!({"kind": "herdr_core"});
        }),
    ] {
        let mut doc = bind_v2.clone();
        mutate(&mut doc);
        assert!(
            serde_json::from_value::<Binding>(doc).is_err(),
            "expected mismatch failure for {label}"
        );
    }
}

#[test]
fn readonly_cli_commands_read_pure_v1_team_dir_without_mutating_files_and_stop_works() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = PathBuf::from(FIXTURE);
    let sock = base.join("host.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let reg = base.join("reg");
    let team_dir = base.join("teams/alpha");
    fs::create_dir_all(team_dir.join("roles/lead/launch")).unwrap();
    fs::create_dir_all(team_dir.join("roles/worker/launch")).unwrap();

    let disp = register(&reg, &base, "lead", "s-lead");
    let work = register(&reg, &base, "worker", "s-worker");
    fs::write(
        team_dir.join("team.json"),
        serde_json::to_vec(&v1_team_json(&base, &bin, &sock, &reg, Some(1))).unwrap(),
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/lead/context.json"),
        serde_json::to_vec(&disp).unwrap(),
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/worker/context.json"),
        serde_json::to_vec(&work).unwrap(),
    )
    .unwrap();
    let paths = V1Paths {
        base: &base,
        bin: &bin,
        sock: &sock,
        reg: &reg,
    };
    fs::write(
        team_dir.join("roles/lead/launch/record.json"),
        serde_json::to_vec(&v1_record_json(
            &paths,
            "lead",
            &disp.instance,
            "w9:p-lead",
            None,
        ))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/worker/launch/record.json"),
        serde_json::to_vec(&v1_record_json(
            &paths,
            "worker",
            &work.instance,
            "w9:p-worker",
            Some(1),
        ))
        .unwrap(),
    )
    .unwrap();
    let binding_path = team_dir.join("roles/worker/binding.json");
    fs::write(
        &binding_path,
        serde_json::to_vec(&v1_binding_json(&bin, &sock, &reg, &disp, &work, None)).unwrap(),
    )
    .unwrap();
    feedback::write_binding_ref(&reg, &work.instance, &binding_path).unwrap();
    fs::write(
        team_dir.join("roles/worker/binding.json.receipts.jsonl"),
        format!(
            "{}\n",
            json!({
                "recorded_ms": 1000,
                "team": "alpha",
                "dispatcher_instance": disp.instance,
                "worker_instance": work.instance,
                "id": "m-v1",
                "from": "lead",
                "to": "worker",
                "delivery": "channel_accepted",
                "transport": "accepted"
            })
        ),
    )
    .unwrap();

    let before = snapshot_bytes(&base);

    let status_out = run_cli(&["team", "status", team_dir.to_str().unwrap(), "--json"]);
    assert!(
        status_out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&status_out.stdout),
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_doc: Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_doc["incomplete"], false);
    assert_eq!(status_doc["roles"][1]["binding"]["status"], "consistent");
    assert_eq!(
        status_doc["roles"][1]["capabilities"]["idle_gate"],
        "hook_only"
    );

    let trace_out = run_cli(&["trace", team_dir.to_str().unwrap(), "--json"]);
    assert!(
        trace_out.status.success(),
        "{}",
        String::from_utf8_lossy(&trace_out.stderr)
    );

    let query_out = run_cli(&["message", "query", binding_path.to_str().unwrap(), "m-v1"]);
    assert!(
        query_out.status.success(),
        "{}",
        String::from_utf8_lossy(&query_out.stderr)
    );
    let query_doc: Value = serde_json::from_slice(&query_out.stdout).unwrap();
    assert_eq!(query_doc["delivery"]["status"], "channel_accepted");

    let after = snapshot_bytes(&base);
    assert_eq!(
        before, after,
        "read-only commands must never mutate v1 files on disk"
    );

    // `team stop` cleanly handles already-stopped v1 records.
    let stop_out = run_cli(&["team", "stop", team_dir.to_str().unwrap()]);
    assert!(
        stop_out.status.success(),
        "{}",
        String::from_utf8_lossy(&stop_out.stderr)
    );
}

#[test]
fn host_adapter_capabilities_and_spec_accessors_cover_both_adapters() {
    let tui_codex = HostAdapter::HerdrTui.capabilities(&AgentKind::Codex);
    assert_eq!(
        tui_codex.session_integrity,
        SessionIntegrity::PreSubmitCheck
    );
    assert_eq!(tui_codex.idle_gate, IdleGate::HookOnly);
    assert_eq!(tui_codex.tool_policy_host, ToolPolicyHost::FailClosed);
    assert_eq!(tui_codex.context_meter, ContextMeter::Unknown);
    assert_eq!(tui_codex.intake_idempotency, IntakeIdempotency::AtMostOnce);
    assert_eq!(
        tui_codex.endpoint_identity,
        EndpointIdentity::UnixSocketInode
    );
    assert!(!tui_codex.has_delivery_hold_window);
    assert!(!tui_codex.supports_native_working_report);
    assert!(tui_codex.supports_interactive_compact);

    let tui_oc = HostAdapter::HerdrTui.capabilities(&AgentKind::OpenCode);
    assert_eq!(tui_oc.idle_gate, IdleGate::None);
    assert!(!tui_oc.supports_interactive_compact);

    let core_agy = HostAdapter::HerdrCore.capabilities(&AgentKind::Antigravity);
    assert_eq!(
        core_agy.session_integrity,
        SessionIntegrity::PreInvocationAtomic
    );
    assert_eq!(core_agy.idle_gate, IdleGate::NativeIfIdle);
    assert_eq!(core_agy.context_meter, ContextMeter::NativeStepTokens);
    assert!(core_agy.has_delivery_hold_window);
    assert!(core_agy.supports_native_working_report);
    assert!(core_agy.supports_interactive_compact);

    let core_oc = HostAdapter::HerdrCore.capabilities(&AgentKind::OpenCode);
    assert_eq!(core_oc.idle_gate, IdleGate::None);
    assert!(!core_oc.supports_interactive_compact);

    cover_spec_enum_accessors();
}

fn cover_spec_enum_accessors() {
    let mut cfg_tui = HostConfig::HerdrTui {
        host: None,
        workspace_label: Some("ws".into()),
        team_workspace: Some("w1".into()),
    };
    assert!(cfg_tui.matches_runtime(&Runtime::Tui));
    assert!(!cfg_tui.matches_runtime(&Runtime::Core));
    assert!(cfg_tui.tui_host_mut().is_none());
    assert!(cfg_tui.core_app().is_none());
    assert!(cfg_tui.core_app_mut().is_none());
    assert!(cfg_tui.core_app_target().is_none());
    assert!(cfg_tui.core_team_project().is_none());

    let mut cfg_core = HostConfig::HerdrCore {
        app: None,
        app_target: None,
        team_project: None,
    };
    assert!(cfg_core.matches_runtime(&Runtime::Core));
    assert!(cfg_core.tui_host().is_none());
    assert!(cfg_core.tui_host_mut().is_none());
    assert!(cfg_core.tui_workspace_label().is_none());
    assert!(cfg_core.tui_team_workspace().is_none());
    assert!(cfg_core.core_app_mut().is_none());

    let team_tui = HostTeamConfig::HerdrTui {
        host: None,
        workspace_label: None,
    };
    assert!(team_tui.core_app_target().is_none());
    let team_core = HostTeamConfig::HerdrCore { app_target: None };
    assert!(team_core.tui_host().is_none());
    assert!(team_core.tui_workspace_label().is_none());

    let pl_tui = RoleHostPlacement::HerdrTui {};
    assert!(pl_tui.matches_runtime(&Runtime::Tui));
    assert!(pl_tui.core_tab_id().is_none());

    let mut rec_core = HostRecordState::default_for(&Runtime::Core);
    rec_core.set_socket_inode(Some(9));
    assert_eq!(rec_core.socket_inode(), Some(9));

    let msg_tui = HostMessageConfig::HerdrTui {};
    assert!(msg_tui.matches_runtime(&Runtime::Tui));
    assert!(msg_tui.core_id().is_none());
    assert!(msg_tui.core_version().is_none());

    let bind_core = HostBindingState::for_runtime(&Runtime::Core, 1, 2);
    assert_eq!(bind_core.socket_id(), (1, 2));

    let _member_core = HostMemberState::HerdrCore { core: None };
}

#[cfg(target_os = "linux")]
#[test]
fn oversized_tui_prepare_deliver_args_fails_pre_submit_without_unconfirmed() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = make_exec(&base.join("herdr"));
    let sock = base.join("host.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let reg = base.join("reg");
    let disp = register(&reg, &base, "lead", "s-lead");
    let work = register(&reg, &base, "worker", "s-worker");

    let binding: Binding =
        serde_json::from_value(v1_binding_json(&bin, &sock, &reg, &disp, &work, Some(1))).unwrap();
    let huge = "x".repeat(132_000);
    let err = HostAdapter::HerdrTui
        .prepare_deliver_args(&binding.worker, &huge)
        .unwrap_err()
        .to_string();
    assert!(err.contains("nothing submitted"), "{err}");
    assert!(
        !err.contains(crewmoor::message::SUBMISSION_UNCONFIRMED),
        "{err}"
    );
}

struct DenyCompactCoreTransport {
    cwd: PathBuf,
    argv: Vec<String>,
    send_calls: std::cell::Cell<usize>,
}

impl crewmoor::message::Transport for DenyCompactCoreTransport {
    fn call(
        &self,
        _config: &crewmoor::message::Config,
        args: &[String],
    ) -> crewmoor::Result<Value> {
        match args.first().map(String::as_str) {
            Some("server") => Ok(json!({"core": {"id": "c-compact"}, "version": "0.1.23"})),
            Some("get") => Ok(json!({
                "address": "t-work",
                "created_ms": 1,
                "pid": std::process::id(),
                "cwd": self.cwd,
                "argv": self.argv,
                "state": "live",
                "reported": true,
                "status": {"state": "unknown"}
            })),
            Some("send") => {
                self.send_calls.set(self.send_calls.get() + 1);
                Err("denied /compact admission must never invoke terminal.send".into())
            }
            _ => Err(format!("unexpected transport args: {args:?}").into()),
        }
    }
}

#[test]
fn denied_compact_admission_fails_pre_write_without_unconfirmed_or_send_call() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let cwd = std::env::current_dir().unwrap();
    let bin = std::env::current_exe().unwrap();
    let sock = base.join("core.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let app_target = base.join("app.toml");
    fs::write(
        &app_target,
        format!(
            "session = \"s\"\nsocket = \"{}\"\ncore_id = \"c-compact\"\nmachine = \"m\"\n",
            sock.display()
        ),
    )
    .unwrap();
    let reg = base.join("reg");
    let team_dir = base.join("teams/cmp");
    fs::create_dir_all(team_dir.join("roles/worker")).unwrap();
    let team = build_compact_core_team(&cwd, &bin, &app_target, &reg);
    fs::write(
        team_dir.join("team.json"),
        serde_json::to_vec(&team).unwrap(),
    )
    .unwrap();

    let ctx = feedback::register(
        &reg,
        feedback::Registration {
            team: "cmp".into(),
            role: "worker".into(),
            task: "issue-153".into(),
            cwd: cwd.clone(),
            agent: AgentKind::Codex,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some("s-work".into()),
        },
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/worker/context.json"),
        serde_json::to_vec(&ctx).unwrap(),
    )
    .unwrap();
    let stop_ev = json!({
        "session_id": "s-work",
        "cwd": cwd,
        "hook_event_name": "Stop"
    });
    feedback::ingest(
        &reg,
        &ctx.instance,
        &AgentKind::Codex,
        &serde_json::to_vec(&stop_ev).unwrap(),
    )
    .unwrap();

    let mut rec = write_observed_core_record(&cwd, &bin, &app_target, &reg, &team_dir, &ctx);
    let argv = crewmoor::core::launch_argv(&rec);
    rec.agent_image = Some(crewmoor::process::Executable::capture(&bin).unwrap());
    rec.save().unwrap();

    let transport = DenyCompactCoreTransport {
        cwd,
        argv,
        send_calls: std::cell::Cell::new(0),
    };
    let err = crewmoor::team::compact(&team_dir, "worker", &transport)
        .unwrap_err()
        .to_string();
    assert!(err.contains("refusing /compact"), "{err}");
    assert!(
        !err.contains(crewmoor::message::SUBMISSION_UNCONFIRMED),
        "denied /compact admission must not report SUBMISSION_UNCONFIRMED: {err}"
    );
    assert_eq!(transport.send_calls.get(), 0);
}

fn build_compact_core_team(base: &Path, bin: &Path, app_target: &Path, reg: &Path) -> Team {
    serde_json::from_value(json!({
        "team": "cmp",
        "task": "issue-153",
        "runtime": "core",
        "runtime_binary": bin,
        "runtime_version": "hc 0.1.23",
        "app_target": app_target,
        "feedback_registry": reg,
        "evidence": "synthetic",
        "dispatcher": "lead",
        "roles": [
            {"role": "lead", "cwd": base, "agent": "codex", "agent_executable": bin},
            {"role": "worker", "cwd": base, "agent": "codex", "agent_executable": bin}
        ]
    }))
    .unwrap()
}

fn write_observed_core_record(
    base: &Path,
    bin: &Path,
    app_target: &Path,
    reg: &Path,
    team_dir: &Path,
    ctx: &feedback::Context,
) -> Record {
    let app = crewmoor::app::Binding::load(app_target, &Runtime::Core).unwrap();
    let cfg = Config {
        schema_version: Some(CURRENT_SCHEMA_VERSION),
        team: "cmp".into(),
        role: "worker".into(),
        runtime: Runtime::Core,
        cwd: base.to_path_buf(),
        store: team_dir.join("roles/worker"),
        endpoint_dir: None,
        runtime_binary: bin.to_path_buf(),
        runtime_version: "hc 0.1.23".into(),
        agent: AgentKind::Codex,
        agent_executable: bin.to_path_buf(),
        agent_version: None,
        agent_args: Vec::new(),
        feedback_instance: Some(ctx.instance.clone()),
        initial_prompt: None,
        opencode: None,
        feedback_registry: Some(reg.to_path_buf()),
        tool_guard: None,
        label: None,
        trust_cwd: false,
        defer_initial_prompt: false,
        auto_compact_override: None,
        host_spec: Some(HostConfig::HerdrCore {
            app: Some(app),
            app_target: None,
            team_project: None,
        }),
    };
    let mut rec = Record::prepare(cfg, &crewmoor::team::launch_root(team_dir, "worker")).unwrap();
    rec.phase = crewmoor::record::Phase::Observed;
    rec.accepted = Some(true);
    rec.server = Some(crewmoor::process::identity(std::process::id()).unwrap());
    rec.handle = Some("t-work".into());
    rec.created_ms = Some(1);
    rec.capture_socket().unwrap();
    rec.save().unwrap();
    rec
}

fn register(reg: &Path, cwd: &Path, role: &str, sess: &str) -> feedback::Context {
    feedback::register(
        reg,
        feedback::Registration {
            team: "alpha".into(),
            role: role.into(),
            task: "issue-153".into(),
            cwd: cwd.to_path_buf(),
            agent: AgentKind::Codex,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some(sess.into()),
        },
    )
    .unwrap()
}

fn run_cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(args)
        .output()
        .unwrap()
}

fn snapshot_bytes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut map = BTreeMap::new();
    walk_bytes(root, &mut map);
    map
}

fn walk_bytes(dir: &Path, map: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            walk_bytes(&path, map);
        } else if meta.is_file() {
            map.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
}
