//! Owned Herdr App tab naming for `runtime = "core"` teams via CAS `doc.set("herdr-app")` (#85).
use crewmoor::{
    app,
    config::{AgentKind, Config, Runtime},
    failure::NativeFailure,
    record::Record,
    team,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    thread,
};

const FIXTURE: &str = env!("CARGO_BIN_EXE_transport-fixture");

struct TeamFixture {
    dir: tempfile::TempDir,
    socket: PathBuf,
    team_dir: PathBuf,
}

impl TeamFixture {
    fn new(runtime: Runtime, dev_label: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let socket = base.join("core.sock");
        let app_target = base.join("app-target.toml");
        fs::write(
            &app_target,
            format!(
                "session = \"default\"\nsocket = \"{}\"\ncore_id = \"core-85\"\nmachine = \"box\"\n",
                socket.display()
            ),
        )
        .unwrap();
        let team_dir = base.join("state/teams/core-tabs");
        fs::create_dir_all(team_dir.join("roles")).unwrap();
        let team_doc = build_team_json(&base, &socket, &app_target, runtime, dev_label);
        fs::write(
            team_dir.join("team.json"),
            serde_json::to_vec_pretty(&team_doc).unwrap(),
        )
        .unwrap();
        Self {
            dir,
            socket,
            team_dir,
        }
    }

    fn base(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn write_role_record(
        &self,
        role: &str,
        agent: AgentKind,
        label: Option<&str>,
        handle: Option<&str>,
        tab_id: &str,
        phase: &str,
    ) {
        let launch_dir = team::launch_root(&self.team_dir, role);
        fs::create_dir_all(launch_dir.parent().unwrap()).unwrap();
        let config = sample_role_config(
            &self.base(),
            &self.socket,
            &self.team_dir,
            role,
            agent,
            label,
            tab_id,
        );
        let mut record = Record::prepare(config, &launch_dir).unwrap();
        if phase == "no-app" {
            record.config.host_spec = Some(crewmoor::host::spec::HostConfig::HerdrCore {
                app: None,
                app_target: None,
                team_project: None,
            });
            record.phase = crewmoor::record::Phase::Observed;
        } else {
            record.phase = serde_json::from_value(json!(phase)).unwrap();
        }
        record.handle = handle.map(String::from);
        record.save().unwrap();
    }
}

fn build_team_json(
    base: &Path,
    socket: &Path,
    app_target: &Path,
    runtime: Runtime,
    dev_label: Option<&str>,
) -> Value {
    let is_core = runtime == Runtime::Core;
    let runtime_name = if is_core { "core" } else { "tui" };
    let runtime_version = if is_core { "hc 0.1.23" } else { "herdr 0.9.5" };
    let host = if is_core {
        Value::Null
    } else {
        json!({"socket": socket, "server_version": "0.9.4"})
    };
    let target = if is_core {
        json!(app_target)
    } else {
        Value::Null
    };
    json!({
        "team": "core-tabs",
        "task": "issue-85",
        "runtime": runtime_name,
        "runtime_binary": FIXTURE,
        "runtime_version": runtime_version,
        "host": host,
        "app_target": target,
        "feedback_registry": base.join("registry"),
        "evidence": "synthetic",
        "dispatcher": "dispatcher",
        "roles": [
            {
                "role": "dispatcher",
                "cwd": base,
                "agent": "antigravity",
                "agent_executable": FIXTURE,
                "agent_version": "1.5.31",
                "agent_args": [],
                "initial_prompt": null,
                "tab_id": null
            },
            {
                "role": "dev",
                "cwd": base,
                "agent": "antigravity",
                "agent_executable": FIXTURE,
                "agent_version": "1.5.31",
                "agent_args": [],
                "initial_prompt": null,
                "tab_id": null,
                "label": dev_label
            },
            {
                "role": "audit",
                "cwd": base,
                "agent": "codex",
                "agent_executable": FIXTURE,
                "agent_version": "codex-cli 0.177.4",
                "agent_args": [],
                "initial_prompt": null,
                "tab_id": null
            }
        ]
    })
}

fn sample_role_config(
    base: &Path,
    socket: &Path,
    team_dir: &Path,
    role: &str,
    agent: AgentKind,
    label: Option<&str>,
    tab_id: &str,
) -> Config {
    Config {
        schema_version: None,
        team: "core-tabs".into(),
        role: role.into(),
        runtime: Runtime::Core,
        cwd: base.into(),
        store: team_dir.join("roles").join(role),
        endpoint_dir: None,
        runtime_binary: FIXTURE.into(),
        runtime_version: "hc 0.1.23".into(),
        agent,
        agent_executable: FIXTURE.into(),
        agent_version: Some("1.5.31".into()),
        agent_args: Vec::new(),
        host_spec: Some(crewmoor::host::spec::HostConfig::HerdrCore {
            app: Some(app::Binding {
                session: "default".into(),
                socket: socket.into(),
                core_id: "core-85".into(),
                machine: "box".into(),
                space_id: Some("sp-team".into()),
                tab_id: Some(tab_id.into()),
            }),
            app_target: None,
            team_project: None,
        }),
        feedback_instance: None,
        initial_prompt: None,
        opencode: None,
        feedback_registry: Some(base.join("registry")),
        tool_guard: None,
        label: label.map(String::from),
        trust_cwd: false,
        defer_initial_prompt: false,
        auto_compact_override: None,
    }
}

fn layout_doc(tabs: Vec<Value>) -> Value {
    json!({
        "spaces": [
            {
                "id": "sp-team",
                "name": "",
                "folder": "/tmp/project",
                "tabs": tabs,
                "extra_space_field": true
            }
        ],
        "extra_root_field": 42
    })
}

fn tab_node(id: &str, name: &str, terminals: &[&str]) -> Value {
    let children: Vec<Value> = terminals
        .iter()
        .map(|addr| {
            json!({
                "id": format!("adopt:p:{addr}"),
                "type": "block",
                "content": {"terminal": addr}
            })
        })
        .collect();
    json!({
        "id": id,
        "name": name,
        "root": {"id": id, "type": "row", "children": children}
    })
}

fn respond_rpc(stream: &mut UnixStream, state: &Mutex<(u64, Value, usize)>) {
    let mut line = String::new();
    BufReader::new(&*stream).read_line(&mut line).unwrap();
    let req: Value = serde_json::from_str(&line).unwrap();
    let method = req["method"].as_str().unwrap();
    let mut guard = state.lock().unwrap();
    let reply = match method {
        "server.status" => json!({"jsonrpc":"2.0","id":1,"result":{"core":{"id":"core-85"}}}),
        "doc.get" => json!({"jsonrpc":"2.0","id":1,"result":{"version":guard.0,"value":guard.1}}),
        "doc.set" => {
            guard.2 += 1;
            guard.0 += 1;
            guard.1 = req["params"]["value"].clone();
            json!({"jsonrpc":"2.0","id":1,"result":{"version":guard.0}})
        }
        _ => {
            json!({"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"unexpected","data":{"kind":"unknown"}}})
        }
    };
    stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
}

#[test]
fn rename_tabs_updates_owned_tabs_skips_shared_unadopted_and_is_idempotent() {
    let fx = TeamFixture::new(Runtime::Core, Some("dev-custom"));
    fx.write_role_record(
        "dispatcher",
        AgentKind::Antigravity,
        None,
        Some("t1"),
        "tb-disp",
        "observed",
    );
    fx.write_role_record(
        "dev",
        AgentKind::Antigravity,
        Some("dev-custom"),
        Some("t2"),
        "tb-dev",
        "observed",
    );
    fx.write_role_record(
        "audit",
        AgentKind::Codex,
        None,
        Some("t3"),
        "tb-audit",
        "observed",
    );
    let mut doc = layout_doc(vec![
        tab_node("tb-disp", "", &["t1"]),
        tab_node("tb-dev", "dev-custom", &["t2"]),
        // Shared with foreign terminal t99 -> must never be renamed.
        tab_node("tb-audit", "user-tab", &["t3", "t99"]),
    ]);
    let mut version = 10_u64;
    let mut writes = 0_usize;
    let first = team::rename_tabs(&fx.team_dir, &mut |method, params| match method {
        "server.status" => Ok(json!({"core":{"id":"core-85"}})),
        "doc.get" => Ok(json!({"version": version, "value": doc})),
        "doc.set" => {
            assert_eq!(params["version"], version);
            writes += 1;
            version += 1;
            doc = params["value"].clone();
            Ok(json!({"version": version}))
        }
        other => Err(format!("unexpected rpc {other}").into()),
    })
    .unwrap();
    assert_eq!(writes, 1);
    assert_eq!(first["version"], 11);
    assert_eq!(doc["spaces"][0]["tabs"][0]["name"], "dispatcher · agy");
    assert_eq!(doc["spaces"][0]["tabs"][1]["name"], "dev-custom");
    assert_eq!(doc["spaces"][0]["tabs"][2]["name"], "user-tab");
    assert_eq!(doc["extra_root_field"], 42);
    assert_eq!(doc["spaces"][0]["extra_space_field"], true);
    assert_eq!(first["roles"][0]["status"], "renamed");
    assert_eq!(first["roles"][1]["status"], "unchanged");
    assert_eq!(first["roles"][2]["status"], "shared-tab-skipped");
    // Second run is a pure no-op: zero doc.set calls.
    let second = team::rename_tabs(&fx.team_dir, &mut |method, _params| match method {
        "server.status" => Ok(json!({"core":{"id":"core-85"}})),
        "doc.get" => Ok(json!({"version": version, "value": doc})),
        "doc.set" => Err("doc.set must not run when unchanged".into()),
        other => Err(format!("unexpected rpc {other}").into()),
    })
    .unwrap();
    assert_eq!(second["version"], 11);
    assert_eq!(second["roles"][0]["status"], "unchanged");
}

#[test]
fn rename_tabs_handles_not_adopted_stopped_roles_and_validation_errors() {
    let fx = TeamFixture::new(Runtime::Core, None);
    fx.write_role_record(
        "dispatcher",
        AgentKind::Antigravity,
        None,
        Some("t1"),
        "tb-disp",
        "observed",
    );
    fx.write_role_record(
        "dev",
        AgentKind::Antigravity,
        None,
        Some("t2"),
        "tb-dev",
        "target-stopped-host-retained",
    );
    let empty = team::rename_tabs(&fx.team_dir, &mut |method, _| {
        if method == "server.status" {
            return Ok(json!({"core":{"id":"core-85"}}));
        }
        Ok(json!({"version": 0, "value": Value::Null}))
    })
    .unwrap();
    assert_eq!(empty["roles"].as_array().unwrap().len(), 1);
    assert_eq!(empty["roles"][0]["status"], "not-adopted");
    let missing_tab = team::rename_tabs(&fx.team_dir, &mut |method, _| {
        if method == "server.status" {
            return Ok(json!({"core":{"id":"core-85"}}));
        }
        Ok(json!({"version": 2, "value": layout_doc(vec![])}))
    })
    .unwrap();
    assert_eq!(missing_tab["roles"][0]["status"], "not-adopted");
    let wrong_core = team::rename_tabs(&fx.team_dir, &mut |_, _| {
        Ok(json!({"core":{"id":"other-core"}}))
    })
    .unwrap_err()
    .to_string();
    assert!(wrong_core.contains("core identity differs"));
    let tui_fx = TeamFixture::new(Runtime::Tui, None);
    let tui_err = team::rename_tabs(&tui_fx.team_dir, &mut |_, _| unreachable!())
        .unwrap_err()
        .to_string();
    assert!(tui_err.contains("runtime=core"));
}

#[test]
fn rename_tabs_retries_cas_conflict_and_fails_when_conflict_persists() {
    let fx = TeamFixture::new(Runtime::Core, None);
    fx.write_role_record(
        "dispatcher",
        AgentKind::Antigravity,
        None,
        Some("t1"),
        "tb-disp",
        "observed",
    );
    let mut attempts = 0_usize;
    let retried = team::rename_tabs(&fx.team_dir, &mut |method, _| match method {
        "server.status" => Ok(json!({"core":{"id":"core-85"}})),
        "doc.get" => Ok(json!({
            "version": 5 + attempts as u64,
            "value": layout_doc(vec![tab_node("tb-disp", "", &["t1"])])
        })),
        _ => {
            attempts += 1;
            if attempts == 1 {
                return Err(Box::new(NativeFailure {
                    code: "conflict".into(),
                    message: "version mismatch".into(),
                }));
            }
            Ok(json!({"version": 7}))
        }
    })
    .unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(retried["version"], 7);
    let mut persistent = 0_usize;
    let err = team::rename_tabs(&fx.team_dir, &mut |method, _| match method {
        "server.status" => Ok(json!({"core":{"id":"core-85"}})),
        "doc.get" => Ok(json!({
            "version": 5,
            "value": layout_doc(vec![tab_node("tb-disp", "", &["t1"])])
        })),
        _ => {
            persistent += 1;
            Err(Box::new(NativeFailure {
                code: "conflict".into(),
                message: "still conflicted".into(),
            }))
        }
    })
    .unwrap_err()
    .to_string();
    assert_eq!(persistent, 3);
    assert!(err.contains("still conflicted"));
}

#[test]
fn cli_team_rename_tabs_speaks_json_rpc_over_core_socket() {
    let fx = TeamFixture::new(Runtime::Core, Some("dev-tab"));
    fx.write_role_record(
        "dispatcher",
        AgentKind::Antigravity,
        None,
        Some("t1"),
        "tb-disp",
        "observed",
    );
    fx.write_role_record(
        "dev",
        AgentKind::Antigravity,
        Some("dev-tab"),
        Some("t2"),
        "tb-dev",
        "observed",
    );
    // Role with no app binding is skipped cleanly.
    fx.write_role_record(
        "audit",
        AgentKind::Codex,
        None,
        Some("t3"),
        "tb-audit",
        "no-app",
    );
    let listener = UnixListener::bind(&fx.socket).unwrap();
    let state = Arc::new(Mutex::new((
        3_u64,
        layout_doc(vec![
            tab_node("tb-disp", "", &["t1"]),
            tab_node("tb-dev", "", &["t2"]),
        ]),
        0_usize,
    )));
    let server_state = Arc::clone(&state);
    let server = thread::spawn(move || {
        // Expect 3 RPC exchanges: server.status, doc.get, doc.set.
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            respond_rpc(&mut stream, &server_state);
        }
    });
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["team", "rename-tabs"])
        .arg(&fx.team_dir)
        .output()
        .unwrap();
    server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["version"], 4);
    let guard = state.lock().unwrap();
    assert_eq!(guard.2, 1);
    assert_eq!(guard.1["spaces"][0]["tabs"][0]["name"], "dispatcher · agy");
    assert_eq!(guard.1["spaces"][0]["tabs"][1]["name"], "dev-tab");
    // Usage error with wrong arity and TUI error via CLI.
    assert!(
        !Command::new(env!("CARGO_BIN_EXE_crewmoor"))
            .args(["team", "rename-tabs"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let tui_fx = TeamFixture::new(Runtime::Tui, None);
    assert!(
        !Command::new(env!("CARGO_BIN_EXE_crewmoor"))
            .args(["team", "rename-tabs"])
            .arg(&tui_fx.team_dir)
            .output()
            .unwrap()
            .status
            .success()
    );
}
