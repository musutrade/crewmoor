#[path = "support/rule_selection.rs"]
mod rule_selection;
use crewmoor::{app, team::Team};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Fixture {
    dir: tempfile::TempDir,
    _listener: UnixListener,
    input: Value,
    processes: Vec<Child>,
}

#[test]
fn explicit_opencode_options_generate_without_root_model_flags_or_a_launch() {
    let mut fixture = Fixture::new();
    let role = &mut fixture.input["roles"][1];
    role["agent"] = json!("opencode");
    role["agent_executable"] = json!(env!("CARGO_BIN_EXE_opencode-fixture"));
    role["agent_args"] = json!([]);
    role["opencode"] = json!({"agent":"build","model":{"providerID":"fixture-provider","id":"fixture-model","variant":"xhigh"}});
    let output = fixture.run(&[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let team: Team = toml::from_str(&String::from_utf8(output.stdout).unwrap()).unwrap();
    let role = team.role("worker").unwrap();
    assert_eq!(role.agent, crewmoor::config::AgentKind::OpenCode);
    assert!(role.agent_args.is_empty());
    assert_eq!(
        role.opencode
            .as_ref()
            .unwrap()
            .model
            .as_ref()
            .unwrap()
            .variant
            .as_deref(),
        Some("xhigh")
    );
    assert!(role.initial_prompt.as_ref().unwrap().contains("保留我"));
}

#[test]
fn generation_preserves_optional_initialization_for_each_agent_and_runtime() {
    for agent in ["codex", "claude", "opencode"] {
        for core in [false, true] {
            for prompt in [None, Some("初始化：\"中文\" '引号' \\路径 $(literal)")] {
                let mut fixture = Fixture::new();
                let executable = match agent {
                    "opencode" => PathBuf::from(env!("CARGO_BIN_EXE_opencode-fixture")),
                    name => fixture.root().join("bin").join(name),
                };
                let role = &mut fixture.input["roles"][1];
                role["agent"] = json!(agent);
                role["agent_executable"] = json!(executable);
                role["agent_args"] = json!([]);
                role.as_object_mut().unwrap().remove("initial_prompt");
                if let Some(prompt) = prompt {
                    role["initial_prompt"] = json!(prompt);
                }
                let server = core.then(|| fixture.core("0.1.17", "actual-core", layout()));
                let team = parse(&fixture.run(&[]));
                assert_choices(&team, &fixture.input);
                assert_eq!(
                    team.role("worker").unwrap().initial_prompt.as_deref(),
                    prompt
                );
                assert!(!fixture.root().join("registry").exists());
                assert!(!fixture.root().join("teams").exists());
                if let Some(server) = server {
                    assert_eq!(server.join().unwrap().len(), 2);
                }
            }
        }
    }
}

#[test]
fn generation_preserves_role_reminders_independently_and_rejects_oversize() {
    let mut fixture = Fixture::new();
    fixture.input["roles"][0]["message_constraint"] = json!("  first \"约束\"\n\\path  ");
    fixture.input["roles"][1]["message_constraint"] = json!("second reminder");
    let team = parse(&fixture.run(&[]));
    assert_choices(&team, &fixture.input);
    assert_ne!(
        team.roles[0].message_constraint,
        team.roles[1].message_constraint
    );
    for text in ["", " \t\n", &"x".repeat(16_384)] {
        fixture.input["roles"][1]["message_constraint"] = json!(text);
        assert_choices(&parse(&fixture.run(&[])), &fixture.input);
    }
    fixture.input["roles"][1]["message_constraint"] = json!("x".repeat(16_385));
    failed(&fixture.run(&[]));
}

#[test]
fn generation_preserves_role_policy_without_writing_native_hook_files() {
    let mut fixture = Fixture::new();
    fixture.input["roles"][1]["tool_policy"] = serde_json::to_value(rule_selection::policy(
        fixture.root(),
        &crewmoor::config::AgentKind::Codex,
    ))
    .unwrap();
    let team = parse(&fixture.run(&[]));
    let policy = team.roles[1].tool_policy.as_ref().unwrap();
    assert_eq!(policy.rules, fixture.root().join("external-rules.json"));
    assert!(team.roles[0].tool_policy.is_none());
    assert!(!fixture.root().join("registry").exists());
    assert!(!fixture.root().join("teams").exists());
    fixture.input["roles"][1]["tool_policy"]["allow"] = json!([["cargo", "test", "--nocapture"]]);
    failed(&fixture.run(&[]));
}
fn executable(root: &Path, name: &str, config: Value) -> PathBuf {
    let path = root.join(name);
    fs::copy(env!("CARGO_BIN_EXE_transport-fixture"), &path).unwrap();
    fs::write(
        path.with_extension("discovery.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    path
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let socket = root.join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        // Official v0.9.5 flat status fields: running/version/socket; client intentionally differs.
        let runtime = executable(
            &bin,
            "herdr",
            json!({"version":"herdr 0.9.5","status":{
            "status":"running","running":true,"version":"0.9.4","socket":socket,"session":null}}),
        );
        let claude = executable(&bin, "claude", json!({"version":"2.1.316 (Claude Code)"}));
        let codex = executable(&bin, "codex", json!({"version":"codex-cli 0.166.0"}));
        let cwd = root.join("project");
        fs::create_dir(&cwd).unwrap();
        let input = json!({"team":"generation-test","task":"explicit-task","runtime":"tui",
            "runtime_binary":runtime,"runtime_version":"STALE","host":{"socket":socket,"server_version":"STALE"},
            "feedback_registry":root.join("registry"),"evidence":"synthetic","dispatcher":"lead",
            "roles":[{"role":"lead","cwd":cwd,"agent":"claude","agent_executable":claude,"agent_version":"STALE",
                "agent_args":["--model","deepseek/deepseek-flash"]},
                {"role":"worker","cwd":cwd,"agent":"codex","agent_executable":codex,"agent_version":"STALE",
                "agent_args":["--no-alt-screen","--model","gpt-6.1-sol"],"initial_prompt":"Explicit caller prompt: \"保留我\""}]});
        Self {
            dir,
            _listener: listener,
            input,
            processes: Vec::new(),
        }
    }
    fn root(&self) -> &Path {
        self.dir.path()
    }
    fn run(&self, extra: &[&str]) -> Output {
        let template = self.root().join("template.toml");
        fs::write(&template, toml::to_string(&self.input).unwrap()).unwrap();
        Command::new(env!("CARGO_BIN_EXE_crewmoor"))
            .args(["team", "generate"])
            .arg(template)
            .args(extra)
            .env("PATH", self.root().join("bin"))
            .output()
            .unwrap()
    }
    fn status(&self, update: impl FnOnce(&mut Value)) {
        let path = self.root().join("bin/herdr.discovery.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        update(&mut config);
        fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
    }
    fn core(&mut self, server: &str, id: &str, doc: Value) -> thread::JoinHandle<Vec<Value>> {
        self.core_status(server, id, doc, |_| {})
    }
    fn process(&mut self, contaminated: bool) -> u32 {
        let mut command = Command::new(env!("CARGO_BIN_EXE_transport-fixture"));
        for marker in app::CHILD_MARKERS {
            command.env_remove(marker);
        }
        if contaminated {
            command.env("CODEX_SESSION_ID", "synthetic-test-marker");
        }
        let mut child = command
            .arg("hold")
            .env("CREWMOOR_TRANSPORT_HANDSHAKE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut handshake = [0];
        child
            .stdout
            .take()
            .unwrap()
            .read_exact(&mut handshake)
            .unwrap();
        assert_eq!(&handshake, b"R");
        let pid = child.id();
        self.processes.push(child);
        pid
    }
    fn core_status(
        &mut self,
        server: &str,
        id: &str,
        doc: Value,
        update: impl FnOnce(&mut Value),
    ) -> thread::JoinHandle<Vec<Value>> {
        self.input["runtime"] = json!("core");
        self.input.as_object_mut().unwrap().remove("host");
        self.input["runtime_binary"] = json!(executable(
            &self.root().join("bin"),
            "hc",
            json!({"version":"hc 0.1.17"})
        ));
        let socket = self.root().join("core.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let app = app::Binding {
            session: "explicit-routing-session".into(),
            socket,
            core_id: "actual-core".into(),
            machine: "client-route".into(),
            space_id: Some("client-route/sp-known".into()),
            tab_id: Some("client-route/tb-one".into()),
        };
        let target = self.root().join("app-target.toml");
        fs::write(&target, toml::to_string(&app).unwrap()).unwrap();
        self.input["app_target"] = json!(target);
        self.input["roles"][1]["tab_id"] = json!("client-route/tb-two");
        // StatusResult has core.id/name/version; session is NOT fabricated as a server field.
        let mut status = json!({"core":{"id":id,"name":"server-host-name"},"version":server,
            "pid":self.process(false),"uptime_ms":0,"holders":[],"live":0,"finished":0});
        update(&mut status);
        serve(listener, vec![status, doc])
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for child in &mut self.processes {
            if child.try_wait().unwrap().is_none() {
                child.kill().unwrap();
            }
            child.wait().unwrap();
        }
    }
}
fn layout() -> Value {
    json!({"version":1,"value":{"spaces":[{"id":"sp-known","tabs":[{"id":"tb-one"},{"id":"tb-two"}]}]}})
}
fn serve(listener: UnixListener, replies: Vec<Value>) -> thread::JoinHandle<Vec<Value>> {
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut requests = Vec::new();
        for result in replies {
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(pair) => break pair,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "expected discovery RPC missing");
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            requests.push(request);
            let reply = json!({"jsonrpc":"2.0","id":1,"result":result});
            stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
        }
        requests
    })
}
fn parse(output: &Output) -> Team {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    toml::from_slice::<Team>(&output.stdout).unwrap()
}
fn assert_choices(team: &Team, input: &Value) {
    let actual = serde_json::to_value(team).unwrap();
    assert_eq!(actual["schema_version"], 2);
    for key in [
        "team",
        "task",
        "runtime",
        "feedback_registry",
        "evidence",
        "dispatcher",
    ] {
        assert_eq!(actual[key], input[key], "{key}");
    }
    assert_eq!(
        actual["host_spec"]
            .get("app_target")
            .cloned()
            .unwrap_or(Value::Null),
        input.get("app_target").cloned().unwrap_or(Value::Null),
        "app_target"
    );
    for (actual, expected) in actual["roles"]
        .as_array()
        .unwrap()
        .iter()
        .zip(input["roles"].as_array().unwrap())
    {
        for key in [
            "role",
            "cwd",
            "agent",
            "agent_args",
            "initial_prompt",
            "message_constraint",
        ] {
            assert_eq!(actual[key], expected[key], "role {key}");
        }
        assert_eq!(
            actual
                .get("host_placement")
                .and_then(|hp| hp.get("tab_id"))
                .cloned()
                .unwrap_or(Value::Null),
            expected.get("tab_id").cloned().unwrap_or(Value::Null),
            "role tab_id"
        );
    }
}
fn failed(output: &Output) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "failed generation emitted stdout");
}

#[test]
fn tui_stdout_keeps_client_and_server_distinct_and_preserves_exact_task_choices() {
    let mut f = Fixture::new();
    let alias = f.root().join("cwd-alias");
    symlink(f.root().join("project"), &alias).unwrap();
    f.input["roles"][0]["cwd"] = json!(alias);
    let binary_alias = f.root().join("agent-link");
    symlink(f.root().join("bin/claude"), &binary_alias).unwrap();
    f.input["roles"][0]["agent_executable"] = json!(binary_alias);
    let out = f.run(&[]);
    let raw = String::from_utf8(out.stdout.clone()).unwrap();
    assert!(!raw.contains("agent_version"), "{raw}");
    let team = parse(&out);
    assert_choices(&team, &f.input);
    assert_eq!(team.runtime_version, "herdr 0.9.5");
    assert_eq!(team.tui_host().unwrap().server_version, "0.9.4");
    assert_eq!(team.roles[0].agent_version, None);
    assert_eq!(team.roles[1].agent_version, None);
    assert_eq!(team.roles[0].agent_executable, binary_alias);
    let queries = fs::read_to_string(f.root().join("bin/herdr.discovery.queries.jsonl")).unwrap();
    assert_eq!(
        queries
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>(),
        vec![json!(["--version"]), json!(["status", "server", "--json"])]
    );
}
#[test]
fn tui_generation_preserves_workspace_and_role_labels_and_an_external_workspace() {
    let mut f = Fixture::new();
    f.input["workspace_label"] = json!("FQ 455 团队");
    f.input["host"]["workspace_id"] = json!("w3");
    f.input["roles"][0]["label"] = json!("调度 lead");
    let team = parse(&f.run(&[]));
    assert_eq!(team.tui_workspace_label(), Some("FQ 455 团队"));
    assert_eq!(team.tui_host().unwrap().workspace_id.as_deref(), Some("w3"));
    assert_eq!(team.roles[0].label.as_deref(), Some("调度 lead"));
    assert_eq!(team.roles[1].label, None);
    let mut f = Fixture::new();
    f.input["roles"][1]["label"] = json!("bad\nlabel");
    failed(&f.run(&[]));
}
#[test]
fn omitted_factual_fields_discover_path_but_explicit_missing_hint_never_falls_back() {
    let mut f = Fixture::new();
    for key in ["runtime_binary", "runtime_version"] {
        f.input.as_object_mut().unwrap().remove(key);
    }
    f.input["host"]
        .as_object_mut()
        .unwrap()
        .remove("server_version");
    for role in f.input["roles"].as_array_mut().unwrap() {
        for key in ["agent_executable", "agent_version"] {
            role.as_object_mut().unwrap().remove(key);
        }
    }
    let team = parse(&f.run(&[]));
    assert!(team.runtime_binary.is_absolute());
    assert!(team.roles.iter().all(|r| r.agent_executable.is_absolute()));
    f.input["runtime_binary"] = json!(f.root().join("missing-herdr"));
    failed(&f.run(&[]));
    f.input.as_object_mut().unwrap().remove("runtime_binary");
    f.input["roles"][0]["agent_executable"] = json!("claude");
    failed(&f.run(&[]));
}
#[test]
fn antigravity_team_generation_discovers_the_native_agy_binary() {
    let mut fixture = Fixture::new();
    let binary = executable(
        &fixture.root().join("bin"),
        "agy",
        json!({"version":"1.5.22"}),
    );
    let role = &mut fixture.input["roles"][1];
    role["agent"] = json!("antigravity");
    role["agent_args"] = json!(["--mode", "plan"]);
    role.as_object_mut().unwrap().remove("agent_executable");
    let team = parse(&fixture.run(&[]));
    let worker = team.role("worker").unwrap();
    assert_eq!(worker.agent_executable, binary);
    assert_eq!(worker.agent_version, None);
    assert_eq!(worker.agent, crewmoor::config::AgentKind::Antigravity);
}
#[test]
fn requested_new_file_is_valid_and_existing_or_symlink_output_is_never_overwritten() {
    let f = Fixture::new();
    let path = f.root().join("generated.toml");
    let out = f.run(&["--output", path.to_str().unwrap()]);
    assert!(out.status.success());
    let bytes = fs::read(&path).unwrap();
    let team: Team = toml::from_str(std::str::from_utf8(&bytes).unwrap()).unwrap();
    assert_choices(&team, &f.input);
    failed(&f.run(&["--output", path.to_str().unwrap()]));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let link = f.root().join("link.toml");
    symlink(&path, &link).unwrap();
    failed(&f.run(&["--output", link.to_str().unwrap()]));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    failed(&f.run(&[
        "--output",
        f.root().join("no-parent/file").to_str().unwrap(),
    ]));
}
#[test]
fn offline_malformed_missing_and_misrouted_status_never_emit_a_team() {
    for change in [
        "offline",
        "malformed",
        "version",
        "socket",
        "different-socket",
        "query-error",
        "version-error",
    ] {
        let f = Fixture::new();
        let other = f.root().join("other.sock");
        fs::write(&other, "").unwrap();
        f.status(|c| match change {
            "offline" => c["status"]["running"] = json!(false),
            "malformed" => c["malformed_status"] = json!(true),
            "version" => {
                c["status"].as_object_mut().unwrap().remove("version");
            }
            "socket" => {
                c["status"].as_object_mut().unwrap().remove("socket");
            }
            "different-socket" => c["status"]["socket"] = json!(other),
            "query-error" => c["status_error"] = json!(true),
            _ => c["version_error"] = json!(true),
        });
        failed(&f.run(&[]));
    }
}
#[test]
fn exact_launch_constraints_are_checked_without_changing_caller_cwd_or_args() {
    for change in [
        "missing-cwd",
        "relative-cwd",
        "bad-name",
        "bad-args",
        "bad-prompt",
        "bad-tui-arg-control",
        "bad-host",
        "bad-role-tab",
    ] {
        let mut f = Fixture::new();
        match change {
            "missing-cwd" => f.input["roles"][0]["cwd"] = json!(f.root().join("absent")),
            "relative-cwd" => f.input["roles"][0]["cwd"] = json!("relative"),
            "bad-name" => {
                f.input["roles"][0]["role"] = json!("1lead");
                f.input["dispatcher"] = json!("1lead");
            }
            "bad-args" => f.input["roles"][0]["agent_args"] = json!(["--invented"]),
            "bad-prompt" => {
                f.input["roles"][0]["initial_prompt"] = json!("invalid\nstartup prompt")
            }
            "bad-tui-arg-control" => {
                f.input["roles"][0]["agent_args"] = json!(["--model", "bad\nmodel"])
            }
            "bad-host" => {
                f.input.as_object_mut().unwrap().remove("host");
            }
            _ => f.input["roles"][0]["tab_id"] = json!("tb-impossible-on-tui"),
        }
        failed(&f.run(&[]));
    }
}
#[test]
fn missing_nonexecutable_or_relative_agent_fails_while_version_probe_errors_do_not_block() {
    for change in ["missing", "nonexecutable", "relative"] {
        let mut f = Fixture::new();
        let path = f.root().join("bin/claude");
        match change {
            "missing" => f.input["roles"][0]["agent_executable"] = json!(f.root().join("missing")),
            "nonexecutable" => {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap()
            }
            _ => f.input["roles"][0]["agent_executable"] = json!("bin/claude"),
        }
        failed(&f.run(&[]));
    }
    for payload in [json!({"version_error": true}), json!({"version": ""})] {
        let f = Fixture::new();
        let path = f.root().join("bin/claude");
        fs::write(
            path.with_extension("discovery.json"),
            serde_json::to_vec(&payload).unwrap(),
        )
        .unwrap();
        let team = parse(&f.run(&[]));
        assert_eq!(team.roles[0].agent_version, None);
        assert_eq!(team.roles[0].agent_executable, path);
    }
}
#[test]
fn core_uses_existing_profile_and_official_queries_preserving_routing_alias_and_role_tabs() {
    let mut f = Fixture::new();
    let server = f.core("0.1.17", "actual-core", layout());
    let target = PathBuf::from(f.input["app_target"].as_str().unwrap());
    let before = fs::read(&target).unwrap();
    let team = parse(&f.run(&[]));
    assert_choices(&team, &f.input);
    assert_eq!(team.runtime_version, "hc 0.1.17");
    assert_eq!(
        fs::read(&target).unwrap(),
        before,
        "existing app target rewritten"
    );
    let calls = server.join().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0],
        json!({"jsonrpc":"2.0","id":1,"method":"server.status","params":{}})
    );
    assert_eq!(
        calls[1],
        json!({"jsonrpc":"2.0","id":1,"method":"doc.get","params":{"name":"herdr-app"}})
    );
    let app: app::Binding = toml::from_str(std::str::from_utf8(&before).unwrap()).unwrap();
    assert_eq!(app.machine, "client-route");
    assert_eq!(app.session, "explicit-routing-session");
}
#[test]
fn core_mismatch_stale_identity_or_invalid_placement_is_rejected_without_output() {
    for change in ["mismatch", "stale-core", "missing-space", "bad-role-prefix"] {
        let mut f = Fixture::new();
        let mut doc = layout();
        if change == "missing-space" {
            doc["value"]["spaces"] = json!([]);
        }
        let server = f.core(
            if change == "mismatch" {
                "0.1.16"
            } else {
                "0.1.17"
            },
            if change == "stale-core" {
                "replaced-core"
            } else {
                "actual-core"
            },
            doc,
        );
        if change == "bad-role-prefix" {
            f.input["roles"][1]["tab_id"] = json!("other-machine/tb-new");
        }
        let out = f.run(&[]);
        failed(&out);
        let calls = server.join().unwrap();
        assert_eq!(calls.len(), 2);
        if change == "mismatch" {
            assert!(String::from_utf8_lossy(&out.stderr).contains("client/server versions differ"));
        }
    }
}
#[test]
fn core_generation_preserves_new_target_and_role_tabs_in_an_existing_space() {
    for overrides in [false, true] {
        let mut f = Fixture::new();
        let mut doc = layout();
        // Official SharedSpace has serde(default), so an empty space may omit tabs.
        if !overrides {
            doc["value"]["spaces"][0]
                .as_object_mut()
                .unwrap()
                .remove("tabs");
        }
        let server = f.core("0.1.17", "actual-core", doc);
        let target = PathBuf::from(f.input["app_target"].as_str().unwrap());
        let mut app: app::Binding = toml::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        app.tab_id = Some("client-route/tb-new-target".into());
        fs::write(&target, toml::to_string(&app).unwrap()).unwrap();
        f.input["roles"][1]
            .as_object_mut()
            .unwrap()
            .remove("tab_id");
        if overrides {
            f.input["roles"][0]["tab_id"] = json!("client-route/tb-new-lead");
            f.input["roles"][1]["tab_id"] = json!("tb-new-worker");
        }
        let before = fs::read(&target).unwrap();
        let team = parse(&f.run(&[]));
        assert_choices(&team, &f.input);
        assert_eq!(fs::read(&target).unwrap(), before);
        assert!(!f.root().join("registry").exists());
        assert_eq!(server.join().unwrap().len(), 2);
    }
}
#[test]
fn core_generation_rejects_malformed_space_tabs() {
    let mut f = Fixture::new();
    let mut doc = layout();
    doc["value"]["spaces"][0]["tabs"] = json!(null);
    let server = f.core("0.1.17", "actual-core", doc);
    failed(&f.run(&[]));
    assert_eq!(server.join().unwrap().len(), 2);
}
#[test]
fn core_generation_rejects_wrong_base_tab_prefix_before_discovery() {
    let mut f = Fixture::new();
    f.input["runtime"] = json!("core");
    f.input.as_object_mut().unwrap().remove("host");
    let profile = app::Binding {
        session: "selected-session".into(),
        socket: f.root().join("not-contacted.sock"),
        core_id: "selected-core".into(),
        machine: "client-route".into(),
        space_id: Some("sp-known".into()),
        tab_id: Some("other-machine/tb-new".into()),
    };
    let target = f.root().join("invalid-target.toml");
    fs::write(&target, toml::to_string(&profile).unwrap()).unwrap();
    f.input["app_target"] = json!(target);
    let out = f.run(&[]);
    failed(&out);
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid App machine/local identity"));
}
#[test]
fn core_host_requires_process_identity_and_holder_inventory_before_emission() {
    for target in ["missing-process", "missing-inventory"] {
        let mut f = Fixture::new();
        let server = f.core_status("0.1.17", "actual-core", layout(), |status| match target {
            "missing-process" => status["pid"] = json!(u32::MAX),
            _ => {
                status.as_object_mut().unwrap().remove("holders");
            }
        });
        let output = f.root().join("not-created.toml");
        let out = f.run(&["--output", output.to_str().unwrap()]);
        failed(&out);
        assert!(!output.exists());
        assert_eq!(server.join().unwrap().len(), 2);
        assert!(!f.root().join("registry").exists());
    }
}
#[test]
fn core_generation_does_not_reject_host_metadata_removed_by_the_launch_argv() {
    for target in ["server", "holder"] {
        let mut f = Fixture::new();
        let marked = f.process(true);
        let server = f.core_status("0.1.17", "actual-core", layout(), |status| match target {
            "server" => status["pid"] = json!(marked),
            _ => status["holders"] = json!([{"instance":"test-holder","pid":marked}]),
        });
        let out = f.run(&[]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let team: Team = toml::from_str(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
        assert_eq!(team.runtime_version, "hc 0.1.17");
        assert_eq!(server.join().unwrap().len(), 2);
        assert!(!f.root().join("registry").exists());
    }
}
#[test]
fn core_existing_target_file_is_mandatory_and_never_generated_as_a_side_effect() {
    let mut f = Fixture::new();
    f.input["runtime"] = json!("core");
    f.input.as_object_mut().unwrap().remove("host");
    let target = f.root().join("not-created.toml");
    f.input["app_target"] = json!(target);
    failed(&f.run(&[]));
    assert!(!target.exists());
    fs::write(&target, "invalid target").unwrap();
    failed(&f.run(&[]));
    assert_eq!(fs::read_to_string(target).unwrap(), "invalid target");
}

#[test]
fn core_project_placement_remains_explicit_and_generation_creates_no_project_store() {
    let mut f = Fixture::new();
    let server = f.core("0.1.17", "actual-core", json!({"version":0,"value":null}));
    let target = PathBuf::from(f.input["app_target"].as_str().unwrap());
    let mut app: app::Binding = toml::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
    app.space_id = None;
    app.tab_id = None;
    fs::write(&target, toml::to_string(&app).unwrap()).unwrap();
    f.input["roles"][1]
        .as_object_mut()
        .unwrap()
        .remove("tab_id");
    let before = fs::read(&target).unwrap();
    let team = parse(&f.run(&[]));
    assert_choices(&team, &f.input);
    assert_eq!(fs::read(target).unwrap(), before);
    assert!(!f.root().join("registry").exists());
    assert_eq!(server.join().unwrap().len(), 2);
}

#[test]
fn offline_core_profile_fails_without_modification_or_output() {
    let mut f = Fixture::new();
    f.input["runtime"] = json!("core");
    f.input.as_object_mut().unwrap().remove("host");
    f.input["runtime_binary"] = json!(executable(
        &f.root().join("bin"),
        "hc",
        json!({"version":"hc 0.1.17"})
    ));
    let profile = app::Binding {
        session: "chosen-session".into(),
        socket: f.root().join("offline.sock"),
        core_id: "chosen-core".into(),
        machine: "routing-alias".into(),
        space_id: None,
        tab_id: None,
    };
    let target = f.root().join("offline-target.toml");
    let before = toml::to_string(&profile).unwrap();
    fs::write(&target, &before).unwrap();
    f.input["app_target"] = json!(target);
    failed(&f.run(&[]));
    assert_eq!(fs::read_to_string(target).unwrap(), before);
}
#[test]
fn invalid_cli_template_and_unknown_fields_do_not_print_partial_toml() {
    for args in [
        vec!["team", "generate"],
        vec!["team", "generate", "x", "--output"],
        vec!["team", "generate", "x", "--bad", "y"],
    ] {
        failed(
            &Command::new(env!("CARGO_BIN_EXE_crewmoor"))
                .args(args)
                .output()
                .unwrap(),
        );
    }
    let mut f = Fixture::new();
    f.input["invented_field"] = json!(true);
    failed(&f.run(&[]));
}
#[test]
fn generation_preserves_trust_cwd_and_rejects_unsupported_agents() {
    let mut f = Fixture::new();
    let server = f.core("0.1.17", "actual-core", layout());
    f.input["roles"][0]["agent"] = json!("antigravity");
    f.input["roles"][0]["trust_cwd"] = json!(true);
    f.input["roles"][1]["trust_cwd"] = json!(true);
    let out = f.run(&[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    server.join().unwrap();
    let generated: crewmoor::team::Team =
        toml::from_str(&String::from_utf8(out.stdout).unwrap()).unwrap();
    assert!(generated.roles[0].trust_cwd);
    assert!(generated.roles[1].trust_cwd);

    let mut bad = Fixture::new();
    let server = bad.core("0.1.17", "actual-core", layout());
    bad.input["roles"][0]["agent"] = json!("claude");
    bad.input["roles"][0]["trust_cwd"] = json!(true);
    failed(&bad.run(&[]));
    server.join().unwrap();
}

#[test]
fn generation_preserves_auto_compact_override_and_rejects_invalid_or_non_antigravity() {
    let mut f = Fixture::new();
    let server = f.core("0.1.17", "actual-core", layout());
    f.input["roles"][0]["agent"] = json!("antigravity");
    f.input["roles"][0]["auto_compact_override"] = json!("120K");
    let out = f.run(&[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    server.join().unwrap();
    let generated: crewmoor::team::Team =
        toml::from_str(&String::from_utf8(out.stdout).unwrap()).unwrap();
    assert_eq!(
        generated.roles[0].auto_compact_override.as_deref(),
        Some("120K")
    );
    assert_eq!(generated.roles[1].auto_compact_override, None);

    let mut bad_agent = Fixture::new();
    let server = bad_agent.core("0.1.17", "actual-core", layout());
    bad_agent.input["roles"][0]["agent"] = json!("claude");
    bad_agent.input["roles"][0]["auto_compact_override"] = json!("120K");
    failed(&bad_agent.run(&[]));
    server.join().unwrap();

    let mut bad_fmt = Fixture::new();
    let server = bad_fmt.core("0.1.17", "actual-core", layout());
    bad_fmt.input["roles"][0]["agent"] = json!("antigravity");
    bad_fmt.input["roles"][0]["auto_compact_override"] = json!("0%");
    failed(&bad_fmt.run(&[]));
    server.join().unwrap();
}

#[test]
fn generation_keeps_stable_agent_symlinks_on_path_while_canonicalizing_runtime_binary() {
    let mut f = Fixture::new();
    let versions = f.root().join("versions/a");
    fs::create_dir_all(&versions).unwrap();
    let real_claude = versions.join("claude");
    fs::rename(f.root().join("bin/claude"), &real_claude).unwrap();
    let claude_link = f.root().join("bin/claude");
    symlink(&real_claude, &claude_link).unwrap();
    let runtime_link = f.root().join("herdr-link");
    symlink(f.root().join("bin/herdr"), &runtime_link).unwrap();
    f.input["runtime_binary"] = json!(runtime_link);
    f.input["roles"][0]
        .as_object_mut()
        .unwrap()
        .remove("agent_executable");
    let team = parse(&f.run(&[]));
    assert_eq!(team.roles[0].agent_executable, claude_link);
    assert_eq!(team.roles[0].agent_version, None);
    assert_eq!(
        team.runtime_binary,
        f.root().join("bin/herdr").canonicalize().unwrap()
    );
}
