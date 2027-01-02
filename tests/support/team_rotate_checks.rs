//! Integration and negative regression tests for Issue #73 (`crewmoor team rotate`).
use super::common;
use crewmoor::{
    config::{AgentKind, Config},
    engine, feedback,
    message::{self, Binding, Message, Native, Transport},
    native::Runner,
    process,
    record::{Phase, Record},
    team,
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    fs,
    io::Read,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const FIXTURE: &str = env!("CARGO_BIN_EXE_transport-fixture");
const CREWMOOR: &str = env!("CARGO_BIN_EXE_crewmoor");

fn no_layout(_: &crewmoor::app::Binding) -> crewmoor::Result<Value> {
    Err("TUI team must not read an App layout".into())
}

fn write_mock_codex_checker(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let checker = root.join("mock-codex-checker.py");
    let rules = root.join("codex-rules.json");
    let store = root.join("codex-store");
    fs::create_dir_all(&store).unwrap();
    fs::write(&rules, json!({"entries": [], "allow": []}).to_string()).unwrap();
    fs::write(
        &checker,
        r#"#!/usr/bin/env python3
import json, pathlib, sys
mode = sys.argv[1]
if mode == "validate":
    json.loads(pathlib.Path(sys.argv[2]).read_text(encoding="utf-8"))
elif mode == "rules-update":
    dst, src = pathlib.Path(sys.argv[2]), pathlib.Path(sys.argv[3])
    dst.write_text(src.read_text(encoding="utf-8"), encoding="utf-8")
elif mode in ("codex-session-bind", "codex-session-update", "codex-session-end", "codex-session-show"):
    store = pathlib.Path(sys.argv[2])
    req = json.loads(sys.stdin.read())
    sid = req["session"]
    path = store / f"{sid}.json"
    if mode == "codex-session-bind":
        state = {"scope": sid, "session": sid, "revision": 1, "ended": False, "rules": req["rules"]}
        path.write_text(json.dumps(state), encoding="utf-8")
        print(json.dumps(state))
    elif mode == "codex-session-update":
        state = json.loads(path.read_text(encoding="utf-8"))
        state["revision"] += 1
        path.write_text(json.dumps(state), encoding="utf-8")
        print(json.dumps(state))
    elif mode == "codex-session-end":
        if path.is_file():
            state = json.loads(path.read_text(encoding="utf-8"))
            state["ended"] = True
            state["revision"] += 1
            path.write_text(json.dumps(state), encoding="utf-8")
            print(json.dumps(state))
        else:
            print(json.dumps({"scope": sid, "session": sid, "revision": 0, "ended": True}))
    elif mode == "codex-session-show":
        if not path.is_file():
            sys.stderr.write("session is unbound\n")
            sys.exit(1)
        print(path.read_text(encoding="utf-8"))
else:
    sys.exit(1)
"#,
    )
    .unwrap();
    fs::set_permissions(&checker, fs::Permissions::from_mode(0o755)).unwrap();
    (checker, rules, store)
}

struct TuiRotateSetup {
    dir: tempfile::TempDir,
    _listener: UnixListener,
    socket: PathBuf,
    fakes: RefCell<Vec<common::Fake>>,
    role_fake: RefCell<std::collections::BTreeMap<String, usize>>,
}

impl TuiRotateSetup {
    fn new() -> Self {
        let dir = common::directory();
        let socket = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut fakes = Vec::new();
        for index in 0..8 {
            let mut fake = common::Fake::default();
            fake.index = index;
            fakes.push(fake);
        }
        Self {
            dir,
            _listener: listener,
            socket,
            fakes: RefCell::new(fakes),
            role_fake: RefCell::new(std::collections::BTreeMap::new()),
        }
    }

    fn base(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn registry(&self) -> PathBuf {
        self.base().join("registry")
    }

    fn team_dir(&self) -> PathBuf {
        self.base().join("teams/rot-tui")
    }

    fn team_with_codex_store(&self, checker: &Path, rules: &Path, store: &Path) -> team::Team {
        let text = format!(
            r#"team = "rot-tui"
task = "issue-73"
runtime = "tui"
runtime_binary = "{FIXTURE}"
runtime_version = "herdr 0.9.5"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "lead"
[host]
socket = "{socket}"
server_version = "0.9.4"
[[roles]]
role = "lead"
cwd = "{base}"
agent = "claude"
agent_executable = "{FIXTURE}"
[[roles]]
role = "worker"
cwd = "{base}"
agent = "codex"
agent_executable = "{FIXTURE}"
agent_args = ["--no-alt-screen", "--model", "gpt-6.3-astra", "-c", "model_reasoning_effort=\"high\""]
initial_prompt = "Role worker bootstrap prompt"
message_constraint = "Keep worker constraint intact"
[roles.tool_policy]
checker = "{checker}"
rules = "{rules}"
session_store = "{store}"
[[roles]]
role = "peer"
cwd = "{base}"
agent = "claude"
agent_executable = "{FIXTURE}"
"#,
            base = self.base().display(),
            socket = self.socket.display(),
            checker = checker.display(),
            rules = rules.display(),
            store = store.display(),
        );
        let path = self.dir.path().join("team.toml");
        fs::write(&path, text).unwrap();
        team::read(&path).unwrap()
    }

    fn start(&self, config: team::Team) -> Value {
        let next = Cell::new(0usize);
        team::start(config, &self.base(), &mut no_layout, &mut |cfg, root| {
            let idx = next.get();
            next.set(idx + 1);
            let role = cfg.role.clone();
            self.role_fake.borrow_mut().insert(role, idx);
            let fakes = self.fakes.borrow();
            engine::launch(cfg, root, &fakes[idx])
        })
        .unwrap()
    }

    fn record(&self, role: &str) -> Record {
        Record::load(&team::launch_root(&self.team_dir(), role)).unwrap()
    }

    fn instance(&self, role: &str) -> String {
        let path = self.team_dir().join(format!("roles/{role}/context.json"));
        let ctx: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        ctx["instance"].as_str().unwrap().into()
    }

    fn session_start(&self, role: &str, kind: AgentKind, session: &str, source: &str) -> bool {
        let input = if kind == AgentKind::Antigravity {
            json!({"conversationId": session, "cwd": self.base(), "hookEventName": "SessionStart"})
        } else {
            json!({"session_id": session, "cwd": self.base(), "hook_event_name": "SessionStart", "source": source})
        };
        feedback::ingest(
            &self.registry(),
            &self.instance(role),
            &kind,
            &serde_json::to_vec(&input).unwrap(),
        )
        .is_ok()
    }

    fn native_state(&self, roles: &[&str], sessions: &[(&str, &str)]) {
        let fakes = self.fakes.borrow();
        let map = self.role_fake.borrow();
        let mut state = json!({"processes": {}});
        for role in roles {
            let record = self.record(role);
            let kind = record.config.agent.executable_name();
            let fake = &fakes[map[*role]];
            let pane = fake.pane_id();
            let mut agent = json!({
                "agent": kind,
                "pane_id": pane,
                "terminal_id": fake.terminal_id(),
                "workspace_id": fake.workspace_id(),
            });
            if let Some((_, sid)) = sessions.iter().find(|(r, _)| r == role) {
                agent["agent_session"] = json!({"kind": "id", "value": sid});
            }
            state[&pane] = agent;
            state["processes"][&pane] =
                json!([{"name": kind, "pid": common::child_pid(&fake.agent)}]);
        }
        fs::write(self.socket.with_extension("json"), state.to_string()).unwrap();
    }

    fn stop_role_record(&self, root: &Path) -> crewmoor::Result<Record> {
        let mut record = Record::load(root)?;
        let _lock = record.lock()?;
        let old_idx = self.role_fake.borrow()[&record.config.role];
        let fakes = self.fakes.borrow();
        engine::stop(&mut record, &fakes[old_idx])?;
        Ok(record)
    }

    fn rotate_with_fake(&self, worker: &str, new_fake_idx: usize) -> crewmoor::Result<Value> {
        team::rotate(
            &self.team_dir(),
            worker,
            &mut |root| self.stop_role_record(root),
            &mut |cfg, root| {
                self.role_fake
                    .borrow_mut()
                    .insert(cfg.role.clone(), new_fake_idx);
                let fakes = self.fakes.borrow();
                engine::launch(cfg, root, &fakes[new_fake_idx])
            },
        )
    }

    fn stop_all(&self) -> crewmoor::Result<Value> {
        team::stop(&self.team_dir(), &mut |root| {
            let mut record = Record::load(root)?;
            let _lock = record.lock()?;
            let idx = self.role_fake.borrow()[&record.config.role];
            let fakes = self.fakes.borrow();
            engine::stop(&mut record, &fakes[idx])?;
            Ok(record)
        })
    }
}

#[test]
fn tui_worker_rotation_preserves_config_archives_owner_file_supports_multiple_rotations_and_all_team_commands()
 {
    let setup = TuiRotateSetup::new();
    let (checker, rules, store) = write_mock_codex_checker(&setup.base());
    setup.start(setup.team_with_codex_store(&checker, &rules, &store));
    setup.native_state(
        &["lead", "worker", "peer"],
        &[("lead", "lead-s1"), ("peer", "peer-s1")],
    );
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-s1", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-s1", "startup"));
    assert!(setup.session_start("peer", AgentKind::Claude, "peer-s1", "startup"));

    let dir = setup.team_dir();
    team::bind(&dir, "worker", &Native).unwrap();
    team::bind(&dir, "peer", &Native).unwrap();

    let old_inst = setup.instance("worker");
    let old_handle = setup.record("worker").handle.unwrap();
    let lead_inst_before = setup.instance("lead");
    let peer_inst_before = setup.instance("peer");

    // Send one message with receipt so receipts.jsonl exists before rotation.
    let binding_path = dir.join("roles/worker/binding.json");
    let binding1: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();
    let msg1 = Message {
        id: "gen1-req".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "gen1 task".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let receipt1 = message::send_with_receipts(&binding_path, &binding1, &msg1, &Native).unwrap();
    assert_eq!(
        receipt1.envelope.recipient_constraints,
        "Keep worker constraint intact"
    );
    assert!(
        dir.join("roles/worker/binding.json.receipts.jsonl")
            .is_file()
    );

    // Rotation #1.
    let rot1 = setup.rotate_with_fake("worker", 3).unwrap();
    assert_eq!(rot1["rotation"], 1);
    assert_eq!(rot1["previous_instance"], old_inst);
    assert_eq!(rot1["previous_session"], "worker-s1");
    assert_eq!(rot1["previous_handle"], old_handle);
    let inst2 = rot1["feedback_instance"].as_str().unwrap().to_owned();
    assert_ne!(inst2, old_inst);
    assert_ne!(rot1["handle"].as_str().unwrap(), old_handle);
    assert!(team::format_rotate_compact(&rot1).contains("rotation=1"));

    // Verify archive #1 completeness (including TUI owner file <team>.<worker>.json).
    let arch1 = dir.join("roles/worker/rotations/1");
    for expected in [
        "context.json",
        "launch/record.json",
        "rot-tui.worker.json",
        "binding.json",
        "binding.json.receipts.jsonl",
        "tool-policy.json",
    ] {
        assert!(
            arch1.join(expected).is_file(),
            "missing archived {expected}"
        );
    }
    assert!(
        setup
            .registry()
            .join("instances")
            .join(&old_inst)
            .join("context.json")
            .is_file()
    );

    // Old Codex session_store must be ended.
    let s1_store: Value =
        serde_json::from_slice(&fs::read(store.join("worker-s1.json")).unwrap()).unwrap();
    assert_eq!(s1_store["ended"], true);

    // Untouched sibling roles.
    assert_eq!(setup.instance("lead"), lead_inst_before);
    assert_eq!(setup.instance("peer"), peer_inst_before);
    assert!(dir.join("roles/peer/binding.json").is_file());

    // New worker reused team workspace and preserved full agent_args/model/effort/initial_prompt/guard.
    let rec2 = setup.record("worker");
    assert_eq!(
        rec2.tui_workspace_id(),
        setup.record("lead").tui_workspace_id()
    );
    assert_eq!(
        rec2.config.agent_args,
        vec![
            "--no-alt-screen",
            "--model",
            "gpt-6.3-astra",
            "-c",
            "model_reasoning_effort=\"high\"",
        ]
    );
    assert_eq!(
        rec2.config.initial_prompt.as_deref(),
        Some("Role worker bootstrap prompt")
    );
    let guard2 = rec2.config.tool_guard.as_ref().unwrap();
    let snap2: Value = serde_json::from_slice(&fs::read(&guard2.snapshot).unwrap()).unwrap();
    assert_eq!(snap2["context"]["instance"], inst2);

    // Before bind: team status reports unbound cleanly.
    let pre_bind_status = team::status_with_trusted_checker(&dir, Some(&checker)).unwrap();
    assert!(!pre_bind_status.incomplete);
    let w_pre = pre_bind_status
        .roles
        .iter()
        .find(|r| r.role == "worker")
        .unwrap();
    assert_eq!(w_pre.binding.status, "unbound");
    assert_eq!(w_pre.instance.as_deref(), Some(inst2.as_str()));

    // Register SessionStart for gen2 and bind.
    setup.native_state(
        &["lead", "worker", "peer"],
        &[("lead", "lead-s1"), ("peer", "peer-s1")],
    );
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-s2", "startup"));
    let bound2 = team::bind(&dir, "worker", &Native).unwrap();
    assert_eq!(bound2["worker_session"], "worker-s2");

    // Verify status, constraint update, send, allow-rule, compact all work on active gen2.
    let status2 = team::status_with_trusted_checker(&dir, Some(&checker)).unwrap();
    assert!(!status2.incomplete);
    let w_status2 = status2.roles.iter().find(|r| r.role == "worker").unwrap();
    assert_eq!(w_status2.binding.status, "consistent");
    assert_eq!(w_status2.session_store.status, "bound");

    team::update_constraint(&dir, "worker", "Updated post-rotation constraint").unwrap();
    let binding2: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();
    let msg2 = Message {
        id: "gen2-req".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "gen2 short handoff".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let receipt2 = message::send_with_receipts(&binding_path, &binding2, &msg2, &Native).unwrap();
    assert_eq!(
        receipt2.envelope.recipient_constraints,
        "Updated post-rotation constraint"
    );

    let allowed = team::allow_rule_with_trusted_checker(
        &dir,
        "worker",
        &[
            "cargo".into(),
            "test".into(),
            "--test".into(),
            "team".into(),
        ],
        false,
        Some(&checker),
    )
    .unwrap();
    assert_eq!(allowed["session_updated"], true);
    assert_eq!(allowed["revision"], 2);

    let stop_ev =
        json!({"session_id": "worker-s2", "cwd": setup.base(), "hook_event_name": "Stop"});
    feedback::ingest(
        &setup.registry(),
        &inst2,
        &AgentKind::Codex,
        &serde_json::to_vec(&stop_ev).unwrap(),
    )
    .unwrap();
    let compacted = team::compact(&dir, "worker", &Native).unwrap();
    assert_eq!(compacted["transport"], "accepted");

    // Rotation #2: verifies sequential archive 2 while preserving archive 1.
    let rot2 = setup.rotate_with_fake("worker", 4).unwrap();
    assert_eq!(rot2["rotation"], 2);
    assert_eq!(rot2["previous_instance"], inst2);
    assert!(dir.join("roles/worker/rotations/1/context.json").is_file());
    assert!(dir.join("roles/worker/rotations/2/context.json").is_file());
    assert!(dir.join("roles/worker/rotations/2/binding.json").is_file());
    assert!(
        dir.join("roles/worker/rotations/2/rot-tui.worker.json")
            .is_file()
    );
    let s2_store: Value =
        serde_json::from_slice(&fs::read(store.join("worker-s2.json")).unwrap()).unwrap();
    assert_eq!(s2_store["ended"], true);

    setup.native_state(
        &["lead", "worker", "peer"],
        &[("lead", "lead-s1"), ("peer", "peer-s1")],
    );
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-s3", "startup"));
    team::bind(&dir, "worker", &Native).unwrap();
    let stopped = setup.stop_all().unwrap();
    assert_eq!(stopped["roles"].as_array().unwrap().len(), 3);
    let s3_store: Value =
        serde_json::from_slice(&fs::read(store.join("worker-s3.json")).unwrap()).unwrap();
    assert_eq!(s3_store["ended"], true);
}

struct CoreHost<'a>(&'a common::Fake);
impl Runner for CoreHost<'_> {
    fn call(&self, r: &Record, args: &[String]) -> crewmoor::Result<Value> {
        self.0.call(r, args)
    }
    fn boot(&self, _r: &Record) -> crewmoor::Result<process::Identity> {
        process::identity(common::child_pid(&self.0.child).ok_or("missing host")?)
    }
}

fn spawn_hold_host() -> std::process::Child {
    let mut cmd = Command::new(FIXTURE);
    for marker in crewmoor::app::CHILD_MARKERS {
        cmd.env_remove(marker);
    }
    let mut child = cmd
        .arg("hold")
        .env("CREWMOOR_TRANSPORT_HANDSHAKE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut byte = [0];
    child.stdout.take().unwrap().read_exact(&mut byte).unwrap();
    assert_eq!(&byte, b"R");
    child
}

struct CoreRotateSetup {
    dir: tempfile::TempDir,
    _listener: UnixListener,
    fakes: RefCell<Vec<common::Fake>>,
    role_fake: RefCell<std::collections::BTreeMap<String, usize>>,
}

impl CoreRotateSetup {
    fn new(project_placement: bool) -> Self {
        let dir = common::directory();
        let socket = dir.path().join("existing.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut fakes = Vec::new();
        for index in 0..4 {
            let mut fake = common::Fake::default();
            fake.index = index;
            *fake.child.borrow_mut() = Some(spawn_hold_host());
            fakes.push(fake);
        }
        let target = if project_placement {
            format!(
                "session = \"app-stable\"\nsocket = \"{}\"\ncore_id = \"own-core\"\nmachine = \"user-machine\"\n",
                socket.display()
            )
        } else {
            format!(
                "session = \"app-stable\"\nsocket = \"{}\"\ncore_id = \"own-core\"\nmachine = \"user-machine\"\nspace_id = \"user-machine/sp-existing\"\ntab_id = \"tb-existing\"\n",
                socket.display()
            )
        };
        fs::write(dir.path().join("app-target.toml"), target).unwrap();
        Self {
            dir,
            _listener: listener,
            fakes: RefCell::new(fakes),
            role_fake: RefCell::new(std::collections::BTreeMap::new()),
        }
    }

    fn base(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn team_dir(&self) -> PathBuf {
        self.base().join("teams/rot-core")
    }

    fn team_cfg(&self) -> team::Team {
        let text = format!(
            r#"team = "rot-core"
task = "issue-73"
runtime = "core"
runtime_binary = "/no-cli-spawn-allowed"
runtime_version = "hc 0.1.15"
app_target = "{base}/app-target.toml"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "lead"
[[roles]]
role = "lead"
cwd = "{base}"
agent = "claude"
agent_executable = "{FIXTURE}"
[[roles]]
role = "worker"
cwd = "{base}"
agent = "codex"
agent_executable = "{FIXTURE}"
agent_args = ["--model", "gpt-6.3-astra"]
label = "worker · codex"
message_constraint = "Core worker constraint"
"#,
            base = self.base().display(),
        );
        let path = self.dir.path().join("team.toml");
        fs::write(&path, text).unwrap();
        team::read(&path).unwrap()
    }

    fn launch_core(&self, mut cfg: Config, root: &Path, idx: usize) -> crewmoor::Result<Record> {
        self.role_fake.borrow_mut().insert(cfg.role.clone(), idx);
        cfg.resolve_target()?;
        let mut record = Record::prepare(cfg, root)?;
        let fakes = self.fakes.borrow();
        engine::start_prepared(&mut record, &CoreHost(&fakes[idx]))?;
        Ok(record)
    }

    fn start(&self) {
        let next = Cell::new(0usize);
        team::start(
            self.team_cfg(),
            &self.base(),
            &mut |_| {
                Ok(json!({"version":1,"value":{"spaces":[{"id":"sp-existing","tabs":[{"id":"tb-existing"}]}]}}))
            },
            &mut |cfg, root| {
                let idx = next.get();
                next.set(idx + 1);
                self.launch_core(cfg, root, idx)
            },
        )
        .unwrap();
    }

    fn record(&self, role: &str) -> Record {
        Record::load(&team::launch_root(&self.team_dir(), role)).unwrap()
    }

    fn instance(&self, role: &str) -> String {
        self.record(role).config.feedback_instance.unwrap()
    }

    fn session_start(&self, role: &str, kind: AgentKind, session: &str) {
        let input = json!({"session_id": session, "cwd": self.base(), "hook_event_name": "SessionStart", "source": "startup"});
        feedback::ingest(
            &self.base().join("registry"),
            &self.instance(role),
            &kind,
            &serde_json::to_vec(&input).unwrap(),
        )
        .unwrap();
    }

    fn stop_role_record(&self, root: &Path) -> crewmoor::Result<Record> {
        let mut record = Record::load(root)?;
        let _lock = record.lock()?;
        let old_idx = self.role_fake.borrow()[&record.config.role];
        let fakes = self.fakes.borrow();
        engine::stop(&mut record, &CoreHost(&fakes[old_idx]))?;
        Ok(record)
    }

    fn rotate_worker(&self, worker: &str, new_fake_idx: usize) -> crewmoor::Result<Value> {
        team::rotate(
            &self.team_dir(),
            worker,
            &mut |root| self.stop_role_record(root),
            &mut |cfg, root| self.launch_core(cfg, root, new_fake_idx),
        )
    }
}

struct CoreTransport<'a>(&'a CoreRotateSetup);
impl Transport for CoreTransport<'_> {
    fn call(&self, _config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        match args.first().map(String::as_str) {
            Some("server") => Ok(json!({"core": {"id": "own-core"}, "version": "0.1.15"})),
            Some("get") => {
                let fakes = self.0.fakes.borrow();
                let map = self.0.role_fake.borrow();
                for role in ["lead", "worker"] {
                    let rec = self.0.record(role);
                    if rec.handle.as_deref() == Some(args[1].as_str()) {
                        return Ok(fakes[map[role]].terminal(&rec));
                    }
                }
                Err("terminal absent".into())
            }
            Some("send") => Ok(json!({"turn": 1})),
            _ => Err("unexpected core call".into()),
        }
    }
}

fn assert_core_archive(arch: &Path) {
    // Core owner binding file is roles/<worker>/<team>.json.
    for expected in [
        "context.json",
        "launch/record.json",
        "rot-core.json",
        "binding.json",
        "binding.json.receipts.jsonl",
    ] {
        assert!(
            arch.join(expected).is_file(),
            "missing core archive {expected}"
        );
    }
}

fn assert_core_rename_tabs(dir: &Path, lead_handle: &str, worker_handle: &str) {
    let mut doc = json!({
        "version": 1,
        "value": {
            "spaces": [{
                "id": "sp-existing",
                "tabs": [{
                    "id": "tb-existing",
                    "name": "old",
                    "root": {
                        "children": [
                            {"content": {"terminal": lead_handle}},
                            {"content": {"terminal": worker_handle}}
                        ]
                    }
                }]
            }]
        }
    });
    let renamed = team::rename_tabs(dir, &mut |method, params| match method {
        "server.status" => Ok(json!({"core": {"id": "own-core"}})),
        "doc.get" => Ok(doc.clone()),
        "doc.set" => {
            doc["version"] = json!(2);
            doc["value"] = params["value"].clone();
            Ok(json!({"version": 2}))
        }
        _ => Err("unexpected rpc".into()),
    })
    .unwrap();
    // Both roles share `tb-existing`: must report `shared-role-conflict` without overwriting (#140).
    assert_eq!(renamed["version"], 1);
    assert_eq!(renamed["roles"][0]["status"], "shared-role-conflict");
    assert_eq!(renamed["roles"][1]["status"], "shared-role-conflict");
}

fn assert_core_project_placement_rotation() {
    let proj_setup = CoreRotateSetup::new(true);
    proj_setup.start();
    let disp_project = proj_setup.record("lead").core_project().cloned().unwrap();
    proj_setup.rotate_worker("worker", 2).unwrap();
    let worker_project = proj_setup.record("worker").core_project().cloned().unwrap();
    assert_eq!(worker_project.id, disp_project.id);
    assert_eq!(worker_project.space_id, disp_project.space_id);
    assert_ne!(worker_project.tab_id, disp_project.tab_id);
}

#[test]
fn core_worker_rotation_archives_core_owner_file_reuses_app_placement_and_supports_rename_tabs_and_stop()
 {
    let setup = CoreRotateSetup::new(false);
    setup.start();
    setup.session_start("lead", AgentKind::Claude, "lead-c1");
    setup.session_start("worker", AgentKind::Codex, "worker-c1");
    let dir = setup.team_dir();
    let transport = CoreTransport(&setup);
    team::bind(&dir, "worker", &transport).unwrap();
    let binding_path = dir.join("roles/worker/binding.json");
    let b1: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();
    let msg1 = Message {
        id: "core-gen1".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "hello core".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    message::send_with_receipts(&binding_path, &b1, &msg1, &transport).unwrap();

    let rot = setup.rotate_worker("worker", 2).unwrap();
    assert_eq!(rot["rotation"], 1);
    assert_core_archive(&dir.join("roles/worker/rotations/1"));
    assert!(dir.join("roles/worker/rot-core.json").is_file());
    let new_handle = setup.record("worker").handle.unwrap();
    setup.session_start("worker", AgentKind::Codex, "worker-c2");
    team::bind(&dir, "worker", &transport).unwrap();
    let b2: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();
    let msg2 = Message {
        id: "core-gen2".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "gen2".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let receipt2 = message::send_with_receipts(&binding_path, &b2, &msg2, &transport).unwrap();
    assert_eq!(
        receipt2.envelope.recipient_constraints,
        "Core worker constraint"
    );

    assert_core_rename_tabs(&dir, &setup.record("lead").handle.unwrap(), &new_handle);
    let st = team::status(&dir).unwrap();
    assert!(!st.incomplete);

    // Core project placement also preserves shared.project on rotation.
    assert_core_project_placement_rotation();
}

#[test]
fn antigravity_worker_rotation_revokes_old_tickets_and_delivers_deferred_initial_prompt_once() {
    let setup = TuiRotateSetup::new();
    let (checker, rules, store) = write_mock_codex_checker(&setup.base());
    let mut cfg = setup.team_with_codex_store(&checker, &rules, &store);
    cfg.roles[1].agent = AgentKind::Antigravity;
    cfg.roles[1].agent_args = vec!["--model".into(), "gemini-4-neon-high".into()];
    cfg.roles[1].tool_policy = None;
    cfg.roles[1].initial_prompt = Some("Deferred Agy Init".into());
    cfg.roles[1].auto_compact_override = Some("120K".into());
    setup.start(cfg);

    let old_inst = setup.instance("worker");
    let ticket_dir = setup
        .registry()
        .join(crewmoor::message::antigravity::TICKET_DIRECTORY);
    fs::create_dir_all(&ticket_dir).unwrap();
    let pending = ticket_dir.join("old-ticket.pending");
    fs::write(
        &pending,
        json!({
            "recipient_instance": old_inst,
            "expected_conversation_id": "agy-s1",
            "message_id": "old-msg",
            "envelope": "old",
            "created_ms": 1_000_000u64,
            "expires_ms": 9_999_999_999_999u64
        })
        .to_string(),
    )
    .unwrap();

    let now = Instant::now();
    let pauses = RefCell::new(Vec::new());
    let delivered = RefCell::new(Vec::new());
    let mut clock = team::Clock {
        now: || now,
        pause: |d| pauses.borrow_mut().push(d),
    };
    let result = team::rotate_with_pacing(
        &setup.team_dir(),
        "worker",
        Duration::from_secs(5),
        &mut clock,
        &mut |root| {
            let mut record = Record::load(root)?;
            let _lock = record.lock()?;
            let old_idx = setup.role_fake.borrow()[&record.config.role];
            let fakes = setup.fakes.borrow();
            engine::stop(&mut record, &fakes[old_idx])?;
            Ok(record)
        },
        &mut |cfg, root| {
            assert!(cfg.defer_initial_prompt);
            assert_eq!(cfg.auto_compact_override.as_deref(), Some("120K"));
            setup.role_fake.borrow_mut().insert(cfg.role.clone(), 3);
            let fakes = setup.fakes.borrow();
            engine::launch(cfg, root, &fakes[3])
        },
        &mut |record, prompt| {
            delivered
                .borrow_mut()
                .push((record.handle.clone(), prompt.to_owned()));
            Ok(())
        },
    )
    .unwrap();

    assert!(
        !pending.exists(),
        "old pending ticket must be revoked on stop"
    );
    assert_eq!(result["initial_prompt_delivery"], "deferred-accepted");
    assert_eq!(*pauses.borrow(), vec![Duration::from_secs(5)]);
    assert_eq!(
        *delivered.borrow(),
        vec![(setup.record("worker").handle, "Deferred Agy Init".into())]
    );
    let new_rec = setup.record("worker");
    assert_eq!(
        new_rec.config.auto_compact_override.as_deref(),
        Some("120K")
    );
    assert!(
        crewmoor::tui::tab_args(&new_rec, "w1")
            .windows(2)
            .any(|w| w == ["--env", "AGY_CLI_AUTO_COMPACT_OVERRIDE=120K"])
    );
}

#[test]
fn rotation_rejects_dispatcher_unknown_unlaunched_stopped_dispatcher_and_socket_drift() {
    let setup = TuiRotateSetup::new();
    let (checker, rules, store) = write_mock_codex_checker(&setup.base());
    setup.start(setup.team_with_codex_store(&checker, &rules, &store));
    let dir = setup.team_dir();

    let op_calls = Cell::new(0usize);
    let launch_calls = Cell::new(0usize);
    let mut bump_stop = |_root: &Path| -> crewmoor::Result<Record> {
        op_calls.set(op_calls.get() + 1);
        Err("should not run".into())
    };
    let mut bump_launch = |_cfg: Config, _root: &Path| -> crewmoor::Result<Record> {
        launch_calls.set(launch_calls.get() + 1);
        Err("should not run".into())
    };

    // 1. Reject dispatcher rotation.
    let err = team::rotate(&dir, "lead", &mut bump_stop, &mut bump_launch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not the dispatcher"), "{err}");

    // 2. Reject unknown role.
    let err = team::rotate(&dir, "ghost", &mut bump_stop, &mut bump_launch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not in this team"), "{err}");

    // 3. Reject unlaunched worker (never creates operation.lock).
    let unlaunched_dir = setup.base().join("teams/unlaunched");
    fs::create_dir_all(unlaunched_dir.join("roles")).unwrap();
    fs::copy(dir.join("team.json"), unlaunched_dir.join("team.json")).unwrap();
    let err = team::rotate(&unlaunched_dir, "worker", &mut bump_stop, &mut bump_launch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("has not been launched"), "{err}");
    assert!(!unlaunched_dir.join("roles/worker/operation.lock").exists());

    // 4. Reject CLI bad invocations & dispatcher refusal cleanly.
    for args in [
        vec!["team", "rotate"],
        vec!["team", "rotate", dir.to_str().unwrap()],
        vec!["team", "rotate", dir.to_str().unwrap(), "lead"],
        vec!["team", "rotate", dir.to_str().unwrap(), "worker", "--bad"],
    ] {
        let out = Command::new(CREWMOOR).args(&args).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
    }

    // 5. Reject socket inode drift before stopping worker.
    let mut w_rec = setup.record("worker");
    let next_ino = w_rec.socket_inode().unwrap() + 1;
    w_rec.set_socket_inode(Some(next_ino));
    w_rec.save().unwrap();
    let err = team::rotate(&dir, "worker", &mut bump_stop, &mut bump_launch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("endpoint/socket changed"), "{err}");

    // 6. Reject stopped dispatcher before stopping worker.
    let mut d_rec = setup.record("lead");
    d_rec.phase = Phase::TargetStoppedHostRetained;
    d_rec.save().unwrap();
    let err = team::rotate(&dir, "worker", &mut bump_stop, &mut bump_launch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("dispatcher is not active"), "{err}");

    assert_eq!(op_calls.get(), 0);
    assert_eq!(launch_calls.get(), 0);
}

#[test]
fn unexpected_clear_still_halts_and_late_old_instance_events_or_receipts_never_attach_to_new_session()
 {
    let setup = TuiRotateSetup::new();
    let (checker, rules, store) = write_mock_codex_checker(&setup.base());
    setup.start(setup.team_with_codex_store(&checker, &rules, &store));
    setup.native_state(&["lead", "worker", "peer"], &[("lead", "lead-s1")]);
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-s1", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-s1", "startup"));
    let dir = setup.team_dir();
    team::bind(&dir, "worker", &Native).unwrap();

    let binding_path = dir.join("roles/worker/binding.json");
    let old_binding: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();
    let old_inst = setup.instance("worker");
    message::send_with_receipts(
        &binding_path,
        &old_binding,
        &Message {
            id: "old-task-1".into(),
            from: "lead".into(),
            to: "worker".into(),
            from_host: None,
            to_host: None,
            from_session_ref: None,
            to_session_ref: None,
            reply_to: None,
            content: "gen1".into(),
            handoff: None,
            reply_by: None,
            sla_hint: None,
        },
        &Native,
    )
    .unwrap();

    // Controlled rotation -> new instance & session.
    setup.rotate_with_fake("worker", 3).unwrap();
    let new_inst = setup.instance("worker");
    setup.native_state(&["lead", "worker", "peer"], &[("lead", "lead-s1")]);
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-s2", "startup"));
    team::bind(&dir, "worker", &Native).unwrap();
    let new_binding: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();

    // Late Hook SessionEnd and session-rejected for OLD instance never forward or halt new instance.
    let submitted = setup.socket.with_extension("submitted");
    let _ = fs::remove_file(&submitted);
    let late_end =
        json!({"session_id": "worker-s1", "cwd": setup.base(), "hook_event_name": "SessionEnd"});
    let out_end = feedback::process_hook_event(
        "codex",
        &setup.registry(),
        &old_inst,
        &serde_json::to_vec(&late_end).unwrap(),
        &Native,
    );
    assert!(out_end.recorded);
    assert!(
        !submitted.exists(),
        "late old-instance SessionEnd must not forward"
    );

    let late_clear = json!({"session_id": "stale-clear", "cwd": setup.base(), "hook_event_name": "SessionStart", "source": "clear"});
    let _ = feedback::process_hook_event(
        "codex",
        &setup.registry(),
        &old_inst,
        &serde_json::to_vec(&late_clear).unwrap(),
        &Native,
    );
    assert!(
        !submitted.exists(),
        "late old-instance halt must not forward"
    );

    // Old archived binding cannot deliver; active receipt query never sees old-task-1.
    let archived_binding: Binding = serde_json::from_slice(
        &fs::read(dir.join("roles/worker/rotations/1/binding.json")).unwrap(),
    )
    .unwrap();
    assert!(
        message::send(
            &archived_binding,
            &Message {
                id: "late-reply".into(),
                from: "worker".into(),
                to: "lead".into(),
                from_host: None,
                to_host: None,
                from_session_ref: None,
                to_session_ref: None,
                reply_to: Some("old-task-1".into()),
                content: "stale".into(),
                handoff: None,
                reply_by: None,
                sla_hint: None,
            },
            &Native
        )
        .is_err()
    );
    let q = message::query(&binding_path, &new_binding, "old-task-1").unwrap();
    assert_eq!(q.delivery.status, "no_record");

    // New instance is completely unaffected and still sends cleanly.
    let st = team::status_with_trusted_checker(&dir, Some(&checker)).unwrap();
    let w = st.roles.iter().find(|r| r.role == "worker").unwrap();
    assert_eq!(w.feedback.as_ref().unwrap().halt.status, "not_halted");
    assert_eq!(w.binding.status, "consistent");
    assert!(
        message::send(
            &new_binding,
            &Message {
                id: "new-task-1".into(),
                from: "lead".into(),
                to: "worker".into(),
                from_host: None,
                to_host: None,
                from_session_ref: None,
                to_session_ref: None,
                reply_to: None,
                content: "gen2".into(),
                handoff: None,
                reply_by: None,
                sla_hint: None,
            },
            &Native
        )
        .is_ok()
    );

    // Unexpected /clear inside active gen2 STILL triggers session-rejected halt and refuses send.
    assert!(!setup.session_start("worker", AgentKind::Codex, "unexpected-clear", "clear"));
    let view = feedback::show(&setup.registry(), &new_inst).unwrap();
    assert_eq!(
        view["latest_session_rejection"]["native_session_id"],
        "unexpected-clear"
    );
    let err = message::send(
        &new_binding,
        &Message {
            id: "after-unexpected-clear".into(),
            from: "lead".into(),
            to: "worker".into(),
            from_host: None,
            to_host: None,
            from_session_ref: None,
            to_session_ref: None,
            reply_to: None,
            content: "blocked".into(),
            handoff: None,
            reply_by: None,
            sla_hint: None,
        },
        &Native,
    )
    .unwrap_err()
    .to_string();
    let blocked = err.contains("halted") || err.contains("changed native session");
    assert!(blocked, "{err}");
}

#[test]
fn rotation_stop_or_launch_failure_retains_evidence_and_refuses_blind_retry() {
    // Case A: stop failure retains original roles/worker untouched and refuses retry.
    let setup_stop = TuiRotateSetup::new();
    let (checker, rules, store) = write_mock_codex_checker(&setup_stop.base());
    setup_stop.start(setup_stop.team_with_codex_store(&checker, &rules, &store));
    let dir_stop = setup_stop.team_dir();
    let old_inst = setup_stop.instance("worker");
    let launch_calls = Cell::new(0usize);
    let err = team::rotate(
        &dir_stop,
        "worker",
        &mut |root| {
            let mut record = Record::load(root)?;
            record.phase = Phase::UnknownOutcome;
            record.save()?;
            Err("simulated stop outcome unknown".into())
        },
        &mut |_cfg, _root| {
            launch_calls.set(launch_calls.get() + 1);
            Err("must not launch".into())
        },
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("rotate failed at stop stage"), "{err}");
    assert!(err.contains("original role state retained"), "{err}");
    assert_eq!(launch_calls.get(), 0);
    assert!(!dir_stop.join("roles/worker/rotations").exists());
    assert_eq!(setup_stop.instance("worker"), old_inst);

    // Blind retry after uncertain stop must be refused immediately.
    let retry_err = team::rotate(
        &dir_stop,
        "worker",
        &mut |_| Err("should not run".into()),
        &mut |_, _| Err("should not run".into()),
    )
    .unwrap_err()
    .to_string();
    assert!(retry_err.contains("uncertain phase"), "{retry_err}");

    // Case B: stop succeeds, launch fails -> archive kept, new launch evidence retained, retry refused.
    let setup_launch = TuiRotateSetup::new();
    let (checker2, rules2, store2) = write_mock_codex_checker(&setup_launch.base());
    setup_launch.start(setup_launch.team_with_codex_store(&checker2, &rules2, &store2));
    let dir_launch = setup_launch.team_dir();
    let old_inst2 = setup_launch.instance("worker");
    *setup_launch.fakes.borrow()[3].fail.borrow_mut() = true;
    let launch_attempts = Cell::new(0usize);
    let err2 = team::rotate(
        &dir_launch,
        "worker",
        &mut |root| setup_launch.stop_role_record(root),
        &mut |cfg, root| {
            launch_attempts.set(launch_attempts.get() + 1);
            let fakes = setup_launch.fakes.borrow();
            engine::launch(cfg, root, &fakes[3])
        },
    )
    .unwrap_err()
    .to_string();
    assert!(err2.contains("new session launch failed"), "{err2}");
    assert!(err2.contains("new launch record retained at"), "{err2}");
    assert_eq!(launch_attempts.get(), 1);
    assert!(
        dir_launch
            .join("roles/worker/rotations/1/context.json")
            .is_file()
    );
    assert_ne!(setup_launch.instance("worker"), old_inst2);
    let failed_rec = setup_launch.record("worker");
    assert_eq!(failed_rec.phase, Phase::UnknownOutcome);

    // Blind retry after failed launch is refused on UnknownOutcome.
    let retry_err2 = team::rotate(
        &dir_launch,
        "worker",
        &mut |_| Err("should not run".into()),
        &mut |_, _| Err("should not run".into()),
    )
    .unwrap_err()
    .to_string();
    assert!(retry_err2.contains("uncertain phase"), "{retry_err2}");
}

#[test]
fn rotation_rejects_mismatched_metadata_non_stopped_result_and_archives_claude_settings_and_unreleased_owner()
 {
    // 1. Claude worker with tool_policy archives tool-policy-claude-settings.json and unreleased owner file.
    let setup = TuiRotateSetup::new();
    let (checker, rules, _) = write_mock_codex_checker(&setup.base());
    let mut cfg = setup.team_with_codex_store(&checker, &rules, &setup.base().join("unused"));
    cfg.roles[1].agent = AgentKind::Claude;
    cfg.roles[1].agent_args = vec!["--model".into(), "claude-sonnet-5-5".into()];
    cfg.roles[1].tool_policy =
        Some(serde_json::from_value(json!({"checker": checker, "rules": rules})).unwrap());
    setup.start(cfg);
    let dir = setup.team_dir();
    assert!(
        dir.join("roles/worker/tool-policy-claude-settings.json")
            .is_file()
    );

    // Mock operate marks stopped WITHOUT calling record.release() so owner file stays on disk until archive renames it.
    let rot = team::rotate(
        &dir,
        "worker",
        &mut |root| {
            let mut rec = Record::load(root)?;
            rec.phase = Phase::TargetStoppedHostRetained;
            rec.save()?;
            Ok(rec)
        },
        &mut |cfg, root| {
            setup.role_fake.borrow_mut().insert(cfg.role.clone(), 3);
            let fakes = setup.fakes.borrow();
            engine::launch(cfg, root, &fakes[3])
        },
    )
    .unwrap();
    assert_eq!(rot["rotation"], 1);
    assert!(
        dir.join("roles/worker/rotations/1/tool-policy-claude-settings.json")
            .is_file()
    );
    assert!(
        dir.join("roles/worker/rotations/1/rot-tui.worker.json")
            .is_file()
    );
    assert!(
        dir.join("roles/worker/tool-policy-claude-settings.json")
            .is_file()
    );

    // 2. If operate returns Ok without reaching a stopped phase, rotation refuses before archiving.
    let err = team::rotate(
        &dir,
        "worker",
        &mut |root| Record::load(root),
        &mut |_, _| Err("must not launch".into()),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("non-stopped phase"), "{err}");
    assert!(!dir.join("roles/worker/rotations/2").exists());

    // 3. Mismatched context.json vs record feedback_instance is refused before stop.
    let ctx_path = dir.join("roles/worker/context.json");
    let orig_ctx = fs::read(&ctx_path).unwrap();
    let mut bad_ctx: Value = serde_json::from_slice(&orig_ctx).unwrap();
    bad_ctx["instance"] = json!("00000000000000000000000000000000");
    fs::write(&ctx_path, serde_json::to_vec(&bad_ctx).unwrap()).unwrap();
    let err = team::rotate(
        &dir,
        "worker",
        &mut |_| Err("must not stop".into()),
        &mut |_, _| Err("must not launch".into()),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("disagrees with role context"), "{err}");
    fs::write(&ctx_path, orig_ctx).unwrap();

    // 4. Mismatched launch record agent vs team.json is refused before stop.
    let mut rec = setup.record("worker");
    rec.config.agent = AgentKind::Codex;
    rec.save().unwrap();
    let err = team::rotate(
        &dir,
        "worker",
        &mut |_| Err("must not stop".into()),
        &mut |_, _| Err("must not launch".into()),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("disagrees with team.json"), "{err}");

    // 5. CLI rotate_native hits runtime version mismatch before touching role state.
    let out = Command::new(CREWMOOR)
        .args([
            "team",
            "rotate",
            dir.to_str().unwrap(),
            "worker",
            "--compact",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[test]
fn tui_ambiguous_launch_timeout_is_refused_retains_record_and_blocks_blind_re_rotation() {
    let setup = TuiRotateSetup::new();
    let (checker, rules, store) = write_mock_codex_checker(&setup.base());
    setup.start(setup.team_with_codex_store(&checker, &rules, &store));
    let dir = setup.team_dir();
    let old_inst = setup.instance("worker");

    // Simulate TUI agent start timeout: accepted=None, request_error=Some("timeout"), phase=Observed.
    *setup.fakes.borrow()[3].ambiguous.borrow_mut() = true;
    let err = setup.rotate_with_fake("worker", 3).unwrap_err().to_string();
    assert!(err.contains("admission is unconfirmed"), "{err}");
    assert!(err.contains("accepted=None"), "{err}");
    assert!(err.contains("request_error=Some(\"timeout\")"), "{err}");
    assert!(err.contains("record retained at"), "{err}");
    assert!(err.contains("do not bind or retry blindly"), "{err}");
    assert!(!err.contains("next_step"), "{err}");

    // Old generation archived; new record preserved with Observed + process_verified yet unconfirmed.
    assert!(dir.join("roles/worker/rotations/1/context.json").is_file());
    let new_rec = setup.record("worker");
    assert_ne!(
        new_rec.config.feedback_instance.as_deref(),
        Some(old_inst.as_str())
    );
    assert_eq!(new_rec.accepted, None);
    assert_eq!(new_rec.request_error.as_deref(), Some("timeout"));
    assert_eq!(new_rec.phase, Phase::Observed);
    assert!(new_rec.process_verified);

    // Blind re-rotation against the unconfirmed active record must be refused with 0 stop/launch calls.
    let stop_calls = Cell::new(0usize);
    let launch_calls = Cell::new(0usize);
    let retry_err = team::rotate(
        &dir,
        "worker",
        &mut |_| {
            stop_calls.set(stop_calls.get() + 1);
            Err("must not stop".into())
        },
        &mut |_, _| {
            launch_calls.set(launch_calls.get() + 1);
            Err("must not launch".into())
        },
    )
    .unwrap_err()
    .to_string();
    assert!(
        retry_err.contains("unconfirmed launch outcome"),
        "{retry_err}"
    );
    assert_eq!(stop_calls.get(), 0);
    assert_eq!(launch_calls.get(), 0);
}

#[test]
fn rotation_rejects_corrupt_or_mismatched_dispatcher_context_and_target_removed_phases() {
    let setup = TuiRotateSetup::new();
    let (checker, rules, store) = write_mock_codex_checker(&setup.base());
    setup.start(setup.team_with_codex_store(&checker, &rules, &store));
    let dir = setup.team_dir();

    let stop_calls = Cell::new(0usize);
    let launch_calls = Cell::new(0usize);
    let mut no_stop = |_: &Path| -> crewmoor::Result<Record> {
        stop_calls.set(stop_calls.get() + 1);
        Err("must not stop".into())
    };
    let mut no_launch = |_: Config, _: &Path| -> crewmoor::Result<Record> {
        launch_calls.set(launch_calls.get() + 1);
        Err("must not launch".into())
    };

    // 1. Corrupt dispatcher context.json -> refused before stopping worker.
    let disp_ctx_path = dir.join("roles/lead/context.json");
    let orig_disp_ctx = fs::read(&disp_ctx_path).unwrap();
    fs::write(&disp_ctx_path, b"{not json").unwrap();
    assert!(team::rotate(&dir, "worker", &mut no_stop, &mut no_launch).is_err());

    // 2. Dispatcher context.json disagrees with dispatcher record feedback_instance.
    let mut bad_disp_ctx: Value = serde_json::from_slice(&orig_disp_ctx).unwrap();
    bad_disp_ctx["instance"] = json!("00000000000000000000000000000000");
    fs::write(&disp_ctx_path, serde_json::to_vec(&bad_disp_ctx).unwrap()).unwrap();
    let err = team::rotate(&dir, "worker", &mut no_stop, &mut no_launch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("dispatcher launch record disagrees with role context"),
        "{err}"
    );
    fs::write(&disp_ctx_path, &orig_disp_ctx).unwrap();

    // 3. Dispatcher in TargetRemoved phase -> refused before stopping worker.
    let mut disp_rec = setup.record("lead");
    disp_rec.phase = Phase::TargetRemoved;
    disp_rec.save().unwrap();
    let err = team::rotate(&dir, "worker", &mut no_stop, &mut no_launch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("dispatcher is not active"), "{err}");
    disp_rec.phase = Phase::Observed;
    disp_rec.save().unwrap();

    // 4. Worker in TargetRemoved phase -> refused before stopping worker.
    let mut worker_rec = setup.record("worker");
    worker_rec.phase = Phase::TargetRemoved;
    worker_rec.save().unwrap();
    let err = team::rotate(&dir, "worker", &mut no_stop, &mut no_launch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("uncertain phase (TargetRemoved)"), "{err}");

    assert_eq!(stop_calls.get(), 0);
    assert_eq!(launch_calls.get(), 0);
}

#[test]
fn rotation_reports_archive_failure_progress_and_pre_launch_preparation_failure_accurately() {
    // 1. Archive failure after stop reports completed stop, archive path/step, and zero launch calls.
    let setup_arch = TuiRotateSetup::new();
    let (checker, rules, store) = write_mock_codex_checker(&setup_arch.base());
    setup_arch.start(setup_arch.team_with_codex_store(&checker, &rules, &store));
    let dir_arch = setup_arch.team_dir();
    let rotations_dir = dir_arch.join("roles/worker/rotations");
    fs::create_dir(&rotations_dir).unwrap();
    fs::set_permissions(&rotations_dir, fs::Permissions::from_mode(0o500)).unwrap();

    let launch_calls = Cell::new(0usize);
    let err = team::rotate(
        &dir_arch,
        "worker",
        &mut |root| setup_arch.stop_role_record(root),
        &mut |_, _| {
            launch_calls.set(launch_calls.get() + 1);
            Err("must not launch".into())
        },
    )
    .unwrap_err()
    .to_string();
    fs::set_permissions(&rotations_dir, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(err.contains("stopped previous instance"), "{err}");
    assert!(err.contains("rotations/1"), "{err}");
    assert!(err.contains("create archive directory"), "{err}");
    assert!(err.contains("new session not launched"), "{err}");
    assert!(err.contains("do not retry blindly"), "{err}");
    assert_eq!(launch_calls.get(), 0);

    // 2. Launch failure before creating new launch/record.json reports pre-launch preparation stage.
    let setup_prep = TuiRotateSetup::new();
    let (checker2, rules2, store2) = write_mock_codex_checker(&setup_prep.base());
    setup_prep.start(setup_prep.team_with_codex_store(&checker2, &rules2, &store2));
    let dir_prep = setup_prep.team_dir();
    let err2 = team::rotate(
        &dir_prep,
        "worker",
        &mut |root| setup_prep.stop_role_record(root),
        &mut |_, _| Err("simulated pre-record failure".into()),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err2.contains(
            "failed during pre-launch preparation before creating roles/worker/launch/record.json"
        ),
        "{err2}"
    );
    assert!(!err2.contains("new launch record retained at"), "{err2}");
    assert!(!dir_prep.join("roles/worker/launch/record.json").exists());
}
