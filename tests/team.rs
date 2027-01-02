#[path = "support/agy_hook.rs"]
mod agy_hook;
#[path = "support/common.rs"]
mod common;
#[path = "support/opencode_watch.rs"]
mod opencode_watch;
#[path = "support/rule_selection.rs"]
mod rule_selection;
#[path = "support/team_core_checks.rs"]
mod team_core_checks;
#[path = "support/team_opencode_checks.rs"]
mod team_opencode_checks;
#[path = "support/team_rotate_checks.rs"]
mod team_rotate_checks;
#[path = "support/team_status_checks.rs"]
mod team_status_checks;
use crewmoor::{
    config::{self, AgentKind, Host, Runtime},
    engine,
    feedback::{self, INSTANCE_ENV},
    message::{self, Binding, Message, Native},
    native::strings,
    record::Record,
    team,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
};

const FIXTURE: &str = env!("CARGO_BIN_EXE_transport-fixture");

struct Setup {
    dir: tempfile::TempDir,
    _listener: UnixListener,
    socket: std::path::PathBuf,
    fakes: Vec<common::Fake>,
}
impl Setup {
    fn new() -> Self {
        let dir = common::directory();
        let socket = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let fakes = (0..2)
            .map(|index| {
                let mut fake = common::Fake::default();
                fake.index = index;
                fake
            })
            .collect();
        Self {
            _listener: listener,
            socket,
            fakes,
            dir,
        }
    }
    fn base(&self) -> std::path::PathBuf {
        self.dir.path().canonicalize().unwrap()
    }
    fn team(&self) -> team::Team {
        let text = format!(
            r#"team = "smoke"
task = "issue-15"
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
role = "worker"
cwd = "{base}"
agent = "codex"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
agent_args = ["--no-alt-screen"]
initial_prompt = "Read the task file and report once."
[[roles]]
role = "lead"
cwd = "{base}"
agent = "claude"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
initial_prompt = "Claude 初始化：\"原样\""
"#,
            base = self.base().display(),
            socket = self.socket.display(),
        );
        let path = self.dir.path().join("team.toml");
        fs::write(&path, text).unwrap();
        team::read(&path).unwrap()
    }
    fn start(&self) -> crewmoor::Result<Value> {
        self.start_config(self.team())
    }
    fn start_config(&self, config: team::Team) -> crewmoor::Result<Value> {
        let mut next = 0;
        team::start(config, self.dir.path(), &mut no_layout, &mut |cfg, root| {
            let fake = &self.fakes[next];
            next += 1;
            engine::launch(cfg, root, fake)
        })
    }
    fn team_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("teams/smoke")
    }
    /// Roles start dispatcher first: lead uses fake 0, worker fake 1.
    fn fake(&self, record: &Record) -> &common::Fake {
        &self.fakes[usize::from(record.config.role == "worker")]
    }
    fn stop(&self) -> crewmoor::Result<Value> {
        team::stop(&self.team_dir(), &mut |root| {
            let mut record = Record::load(root)?;
            let _lock = record.lock()?;
            let fake = self.fake(&record);
            engine::stop(&mut record, fake)?;
            Ok(record)
        })
    }
    fn instance(&self, role: &str) -> String {
        let path = self.team_dir().join(format!("roles/{role}/context.json"));
        let context: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        context["instance"].as_str().unwrap().into()
    }
    fn session_start(&self, role: &str, kind: AgentKind, session: &str, source: &str) -> bool {
        let input = if kind == AgentKind::Antigravity {
            json!({"conversationId":session,"cwd":self.base(),"hookEventName":"SessionStart"})
        } else {
            json!({"session_id":session,"cwd":self.base(),
                "hook_event_name":"SessionStart","source":source})
        };
        feedback::ingest(
            &self.base().join("registry"),
            &self.instance(role),
            &kind,
            &serde_json::to_vec(&input).unwrap(),
        )
        .is_ok()
    }
    fn record(&self, role: &str) -> Record {
        Record::load(&team::launch_root(&self.team_dir(), role)).unwrap()
    }
    /// Herdr CLI fixture state: Claude has a container session, idle Codex has none.
    fn native_state(&self) {
        let mut state = json!({"processes":{}});
        for role in ["lead", "worker"] {
            let record = self.record(role);
            let kind = record.config.agent.executable_name();
            let fake = self.fake(&record);
            let pane = fake.pane_id();
            let mut agent = json!({"agent":kind,"pane_id":pane,
                "terminal_id":fake.terminal_id(),"workspace_id":fake.workspace_id()});
            if kind == "claude" {
                agent["agent_session"] = json!({"kind":"id","value":"lead-session"});
            }
            if kind == "agy" {
                agent["agent_session"] = json!({"kind":"id","value":"worker-session"});
            }
            state[&pane] = agent;
            state["processes"][&pane] = json!([{"name":kind,"pid":common::child_pid(&fake.agent)}]);
        }
        fs::write(self.socket.with_extension("json"), state.to_string()).unwrap();
    }
}

#[test]
fn team_start_injects_markers_creates_directory_once_and_reports_absolute_path() {
    let setup = Setup::new();
    let started = setup.start().unwrap();
    let dir = setup.team_dir();
    assert_eq!(started["team_dir"], json!(dir));
    assert_eq!(started["roles"][0]["role"], "lead");
    assert_eq!(started["roles"][1]["role"], "worker");
    let snapshot: Value =
        serde_json::from_slice(&fs::read(dir.join("team.json")).unwrap()).unwrap();
    assert_eq!(snapshot["runtime"], "tui");
    for (index, role) in ["lead", "worker"].into_iter().enumerate() {
        let fake = &setup.fakes[index];
        let marker = format!("{INSTANCE_ENV}={}", setup.instance(role));
        let calls = fake.calls.borrow();
        // The dispatcher creates the team workspace; the worker opens a tab in it.
        let action = [["workspace", "create"], ["tab", "create"]][index];
        let create = calls.iter().find(|c| c[..2] == strings(&action));
        let create = create.unwrap();
        assert_eq!(create[create.len() - 2..], [String::from("--env"), marker]);
        assert!(!calls.iter().any(|c| c[0] == "session"));
        let record = setup.record(role);
        assert!(!record.server_owned);
        assert_eq!(record.binding_scope, "workspace");
        assert_eq!(record.server, None);
        assert_eq!(
            record.container_id,
            Some(setup.socket.display().to_string())
        );
    }
    let start = setup.fakes[1].calls.borrow();
    let start = start.iter().find(|c| c[0] == "agent").unwrap();
    assert_eq!(start.last().unwrap(), "Read the task file and report once.");
    let lead = setup.fakes[0].calls.borrow();
    assert_eq!(
        lead.iter()
            .find(|c| c[0] == "agent")
            .unwrap()
            .last()
            .unwrap(),
        "Claude 初始化：\"原样\""
    );
    let again = setup.start().unwrap_err().to_string();
    assert!(again.contains("team directory exists"));
    for fake in &setup.fakes {
        assert_eq!(
            fake.calls
                .borrow()
                .iter()
                .filter(|call| call[0] == "agent")
                .count(),
            1
        );
    }
    assert_eq!(
        snapshot["roles"][1]["initial_prompt"],
        "Claude 初始化：\"原样\""
    );
}

#[test]
fn team_bind_needs_registered_sessions_then_binds_launched_resources_and_messages() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    let dir = setup.team_dir();
    let early = team::bind(&dir, "worker", &Native).unwrap_err().to_string();
    assert!(early.contains("not registered"));
    assert!(!dir.join("roles/worker/binding.json").exists());
    assert!(team::bind(&dir, "lead", &Native).is_err());
    assert!(team::bind(&dir, "nobody", &Native).is_err());
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    let bound = team::bind(&dir, "worker", &Native).unwrap();
    assert_eq!(bound["worker_session"], "worker-session");
    assert!(team::bind(&dir, "worker", &Native).is_err());
    for fake in &setup.fakes {
        assert_eq!(
            fake.calls
                .borrow()
                .iter()
                .filter(|call| call[0] == "agent")
                .count(),
            1
        );
    }
    let binding: Binding =
        serde_json::from_slice(&fs::read(dir.join("roles/worker/binding.json")).unwrap()).unwrap();
    assert!(binding.worker.tui_process().is_some());
    // Only the worker references this binding for Hook forwarding.
    let registry = setup.base().join("registry");
    let reference = feedback::load_binding_ref(&registry, &setup.instance("worker"))
        .unwrap()
        .expect("worker binding reference written on bind");
    assert_eq!(reference.binding, dir.join("roles/worker/binding.json"));
    assert!(
        !registry
            .join("instances")
            .join(setup.instance("lead"))
            .join("dispatcher-binding-ref.json")
            .exists()
    );
    let report = Message {
        id: "report-1".into(),
        from: "worker".into(),
        to: "lead".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "synthetic".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    assert_eq!(
        message::send(&binding, &report, &Native).unwrap().transport,
        "accepted"
    );
    // A changed pane process is refused even though Codex has no container session.
    let mut moved = binding;
    let mut process = moved.worker.tui_process().cloned().unwrap();
    process.pid = std::process::id();
    if let crewmoor::host::spec::HostMemberState::HerdrTui { process: slot, .. } =
        &mut moved.worker.host_member
    {
        *slot = Some(process);
    }
    let error = message::send(&moved, &report, &Native)
        .unwrap_err()
        .to_string();
    assert!(error.contains("process"));
}

fn bind_antigravity(setup: &Setup) -> Binding {
    let mut team_config = setup.team();
    let worker = &mut team_config.roles[0];
    worker.agent = AgentKind::Antigravity;
    worker.agent_args.clear();
    setup.start_config(team_config).unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start(
        "worker",
        AgentKind::Antigravity,
        "worker-session",
        "startup"
    ));
    let result = team::bind(&setup.team_dir(), "worker", &Native).unwrap();
    assert_eq!(result["worker_session"], "worker-session");
    let path = result["binding"].as_str().unwrap();
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn antigravity_role_declares_the_workspace_hook_before_launch() {
    let setup = Setup::new();
    let mut team = setup.team();
    let worker = &mut team.roles[0];
    worker.agent = AgentKind::Antigravity;
    worker.agent_args = strings(&["--model", "gemini-4-neon-high", "--effort", "high"]);
    worker.tool_policy = Some(rule_selection::policy(
        &setup.base(),
        &AgentKind::Antigravity,
    ));
    let error = setup.start_config(team.clone()).unwrap_err().to_string();
    assert!(error.contains("needs its workspace hook"));
    assert!(!setup.team_dir().exists());
    let dir = setup.base().join(".agents");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("hooks.json");
    fs::write(&path, "{}").unwrap();
    assert!(
        setup
            .start_config(team.clone())
            .unwrap_err()
            .to_string()
            .contains("must declare the fixed")
    );
    let command = format!("'{FIXTURE}' antigravity-hook");
    let document = json!({"crewmoor-tool-rule-hook-v1":{"PreToolUse":[{
        "matcher":"^run_command$","hooks":[{"type":"command","command":command,"timeout":10}]
    }]}});
    fs::write(path, document.to_string()).unwrap();
    setup.start_config(team).unwrap();
    let record = setup.record("worker");
    let guard = record.config.tool_guard.as_ref().unwrap();
    let env = crewmoor::tui::workspace_args(&record);
    assert!(env.contains(&format!(
        "TOOL_RULE_HOOK_CONTEXT={}",
        guard.snapshot.display()
    )));
    assert!(env.contains(&format!(
        "TOOL_RULE_HOOK_RULES={}/external-rules.json",
        setup.base().display()
    )));
    assert!(setup.record("lead").config.tool_guard.is_none());
}

#[test]
fn antigravity_tui_team_delivers_exact_envelope_once_through_the_native_hook() {
    let setup = Setup::new();
    let binding = bind_antigravity(&setup);
    let instance = &binding.worker.context.instance;
    let transport = agy_hook::HookTransport::new(instance, "worker-session");
    let message = request("antigravity");
    let receipt = message::send(&binding, &message, &transport).unwrap();
    assert_eq!(receipt.transport, "hook-injected");
    let output = transport.reply.take().unwrap();
    let text = output["injectSteps"][0]["userMessage"].as_str().unwrap();
    assert_eq!(text, receipt.envelope.render().unwrap());
    assert!(text.starts_with("【CrewMoor】lead → worker\n"));
    let sent: Value =
        serde_json::from_slice(&fs::read(setup.socket.with_extension("submitted")).unwrap())
            .unwrap();
    let ticket = transport.ticket.take().unwrap();
    assert_eq!(sent["args"][4], ticket);
    assert!(!sent.to_string().contains(&message.content));
    let repeat = agy_hook::callback(
        &binding.config.feedback_registry,
        instance,
        "worker-session",
        &ticket,
    );
    assert_eq!(repeat["terminationBehavior"], "terminate");
    assert!(!repeat.to_string().contains(&message.content));
}

#[test]
fn antigravity_tui_session_switch_never_releases_the_envelope_to_the_new_conversation() {
    let setup = Setup::new();
    let binding = bind_antigravity(&setup);
    let transport =
        agy_hook::HookTransport::new(&binding.worker.context.instance, "switched-conversation");
    let message = request("refused-delivery");
    let error = message::send(&binding, &message, &transport)
        .unwrap_err()
        .to_string();
    assert!(error.contains("different instance or conversation"));
    let output = transport.reply.take().unwrap();
    assert_eq!(output["terminationBehavior"], "terminate");
    assert!(output["injectSteps"][0]["userMessage"].is_null());
    assert!(!output.to_string().contains(&message.content));
    assert_eq!(
        binding.worker.native_session.as_deref(),
        Some("worker-session")
    );
}

#[test]
fn antigravity_tui_ignores_tickets_whose_delivery_has_expired() {
    struct NoHook;
    impl message::Transport for NoHook {
        fn call(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
            Native.call(config, args)
        }
        fn remaining(&self) -> std::time::Duration {
            std::time::Duration::from_millis(200)
        }
    }
    let setup = Setup::new();
    let binding = bind_antigravity(&setup);
    let error = message::send(&binding, &request("expired"), &NoHook)
        .unwrap_err()
        .to_string();
    assert!(error.contains("Hook did not claim the ticket"));
    let sent: Value =
        serde_json::from_slice(&fs::read(setup.socket.with_extension("submitted")).unwrap())
            .unwrap();
    let output = agy_hook::callback(
        &binding.config.feedback_registry,
        &binding.worker.context.instance,
        "worker-session",
        sent["args"][4].as_str().unwrap(),
    );
    assert_eq!(output["terminationBehavior"], "terminate");
}

#[test]
fn antigravity_tui_cannot_send_as_the_bound_role_from_a_resumed_conversation() {
    let setup = Setup::new();
    let binding = bind_antigravity(&setup);
    let result = agy_hook::callback(
        &binding.config.feedback_registry,
        &binding.worker.context.instance,
        "resumed-other-branch",
        "ordinary human prompt",
    );
    assert_eq!(result, json!({}));
    let submitted = setup.socket.with_extension("submitted");
    let forwarded: Value = serde_json::from_slice(&fs::read(&submitted).unwrap()).unwrap();
    assert!(forwarded.to_string().contains("system_halt_notification"));
    fs::remove_file(&submitted).unwrap();
    let mut outgoing = request("foreign-sender");
    std::mem::swap(&mut outgoing.from, &mut outgoing.to);
    let error = message::send(&binding, &outgoing, &Native)
        .unwrap_err()
        .to_string();
    assert!(error.contains("changed native session"));
    assert!(!submitted.exists());
}

#[test]
fn team_stop_isolates_corrupt_pending_tickets_and_stops_owned_resources() {
    let setup = Setup::new();
    let binding = bind_antigravity(&setup);
    let ticket_dir = binding
        .config
        .feedback_registry
        .join(crewmoor::message::antigravity::TICKET_DIRECTORY);
    fs::create_dir_all(&ticket_dir).unwrap();
    fs::write(ticket_dir.join("corrupt.pending"), b"not json").unwrap();

    setup.stop().unwrap();
    assert!(setup.record("lead").phase.is_stopped());
    assert!(setup.record("worker").phase.is_stopped());
}

#[test]
fn role_constraint_uses_running_config_without_entering_startup_or_rebinding() {
    let setup = Setup::new();
    let mut team = setup.team();
    let text = "  约束 \"原样\" \\path\n第二行  ";
    team.roles[0].message_constraint = Some(text.into());
    let mut next = 0;
    team::start(team, setup.dir.path(), &mut no_layout, &mut |cfg, root| {
        assert!(!cfg.argv().iter().any(|arg| arg == text));
        let fake = &setup.fakes[next];
        next += 1;
        engine::launch(cfg, root, fake)
    })
    .unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    team::bind(&setup.team_dir(), "worker", &Native).unwrap();
    let path = setup.team_dir().join("roles/worker/binding.json");
    let binding: Binding = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(binding.config.worker_constraint.is_none());
    assert_eq!(
        binding.config.team_config,
        Some(setup.team_dir().join("team.json"))
    );
    let snapshot_path = setup.team_dir().join("team.json");
    let snapshot: Value = serde_json::from_slice(&fs::read(&snapshot_path).unwrap()).unwrap();
    assert_eq!(snapshot["roles"][0]["message_constraint"], text);
    team::update_constraint(&setup.team_dir(), "worker", "later edit").unwrap();
    let original = Message {
        id: "snapshot-request".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "A".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let receipt = message::send(&binding, &original, &Native).unwrap();
    assert_eq!(receipt.envelope.recipient_constraints, "later edit");
}

#[test]
fn role_tool_policy_is_bound_to_the_start_context_and_never_injected_into_other_roles() {
    let setup = Setup::new();
    let mut team = setup.team();
    team.roles[0].tool_policy = Some(rule_selection::policy(setup.dir.path(), &AgentKind::Codex));
    let mut next = 0;
    team::start(
        team,
        setup.dir.path(),
        &mut no_layout,
        &mut |config, root| {
            assert_eq!(config.tool_guard.is_some(), config.role == "worker");
            let fake = &setup.fakes[next];
            next += 1;
            engine::launch(config, root, fake)
        },
    )
    .unwrap();
    let worker = setup.record("worker");
    let guard = worker.config.tool_guard.as_ref().unwrap();
    let snapshot: Value = serde_json::from_slice(&fs::read(&guard.snapshot).unwrap()).unwrap();
    assert_eq!(snapshot["context"]["instance"], setup.instance("worker"));
    assert_eq!(snapshot["context"]["registration"]["role"], "worker");
    assert!(setup.record("lead").config.tool_guard.is_none());
    let calls = setup.fakes[1].calls.borrow();
    let argv = calls
        .iter()
        .find(|args| args.get(1).is_some_and(|arg| arg == "start"))
        .unwrap();
    assert!(argv.iter().any(|arg| arg.starts_with("hooks.PreToolUse=")));
}

#[test]
fn clear_after_binding_is_rejected_recorded_and_never_adopted() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    team::bind(&setup.team_dir(), "worker", &Native).unwrap();
    assert!(!setup.session_start("worker", AgentKind::Codex, "after-clear", "clear"));
    let registry = setup.base().join("registry");
    let view = feedback::show(&registry, &setup.instance("worker")).unwrap();
    let rejected = &view["latest_session_rejection"];
    assert_eq!(rejected["native_session_id"], "after-clear");
    assert_eq!(rejected["native"]["source"], "clear");
    assert_eq!(rejected["native"]["associated_session"], "worker-session");
    assert_eq!(view["agent_state"], "unknown");
    let path = setup.team_dir().join("roles/worker/context.json");
    let context: feedback::Context = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let session = feedback::registered_session(&registry, &context).unwrap();
    assert_eq!(session.as_deref(), Some("worker-session"));
    let report = feedback::report(
        &registry,
        &setup.instance("worker"),
        "after-clear",
        "agent",
        "progress",
        "x",
    );
    assert!(report.is_err());
    assert!(!setup.socket.with_extension("submitted").exists());
    let view = feedback::show(&registry, &setup.instance("worker")).unwrap();
    assert_eq!(
        view["latest_session_rejection"]["native"]["from"],
        "agent-report"
    );
    assert_eq!(view["latest_business_report"], Value::Null);
}

#[test]
fn team_stop_closes_only_owned_panes_and_workspaces_and_never_the_host() {
    let setup = Setup::new();
    setup.start().unwrap();
    *setup.fakes[1].extra.borrow_mut() = true;
    let stopped = setup.stop().unwrap();
    assert_eq!(
        stopped["roles"][0]["result"],
        "target-stopped-host-retained"
    );
    for fake in &setup.fakes {
        assert!(*fake.closed.borrow());
        assert!(*fake.workspace_closed.borrow());
        assert!(!*fake.stopped.borrow());
        assert!(!fake.calls.borrow().iter().any(|c| c[0] == "session"));
    }
    assert!(setup.socket.exists());
    for role in ["lead", "worker"] {
        assert!(setup.record(role).binding().is_err());
    }
    let again = setup.stop().unwrap();
    assert_eq!(again["roles"][1]["result"], "target-stopped-host-retained");
}

#[test]
fn failed_role_start_and_stop_keep_the_team_directory_as_evidence() {
    let setup = Setup::new();
    *setup.fakes[1].fail.borrow_mut() = true;
    let error = setup.start().unwrap_err().to_string();
    assert!(error.contains("role worker start failed"));
    let dir = setup.team_dir();
    assert!(dir.join("roles/worker/context.json").exists());
    let calls_before: Vec<_> = setup.fakes.iter().map(|f| f.calls.borrow().len()).collect();
    assert!(
        setup
            .start()
            .unwrap_err()
            .to_string()
            .contains("team directory exists")
    );
    assert_eq!(
        calls_before,
        setup
            .fakes
            .iter()
            .map(|f| f.calls.borrow().len())
            .collect::<Vec<_>>()
    );
    *setup.fakes[0].fail.borrow_mut() = true;
    let error = setup.stop().unwrap_err().to_string();
    assert!(error.contains("team stop incomplete"));
    assert!(dir.join("team.json").exists());
}

#[test]
fn team_configuration_declares_runtime_once_and_needs_an_existing_tui_host() {
    let setup = Setup::new();
    let path = setup.dir.path().join("bad.toml");
    setup.team();
    let text = fs::read_to_string(setup.dir.path().join("team.toml")).unwrap();
    let per_role = text.replace(
        "agent = \"claude\"",
        "agent = \"claude\"\nruntime = \"core\"",
    );
    fs::write(&path, per_role).unwrap();
    assert!(team::read(&path).is_err());
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/team-tui.toml");
    team::read(&example).unwrap().validate().unwrap();
    let mut team = setup.team();
    team.host_spec = None;
    assert!(team.validate().is_err());
    // Core needs app_target instead of host; mixing either way is refused.
    let mut team = setup.team();
    team.runtime = Runtime::Core;
    assert!(team.validate().is_err());
    team.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
        app_target: Some(setup.dir.path().join("app-target.toml")),
    });
    team.validate().unwrap();
    team.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
        app_target: Some("relative/app-target.toml".into()),
    });
    assert!(team.validate().is_err());
    let mut team = setup.team();
    team.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
        app_target: Some(setup.dir.path().join("app-target.toml")),
    });
    assert!(team.validate().is_err());
    let mut team = setup.team();
    team.roles[0].host_placement = Some(crewmoor::host::spec::RoleHostPlacement::HerdrCore {
        tab_id: Some("tb-worker".into()),
    });
    let error = team.validate().unwrap_err().to_string();
    assert!(error.contains("tab_id needs runtime=core"));
    let mut team = setup.team();
    team.roles.truncate(1);
    assert!(team.validate().is_err());
    let mut team = setup.team();
    team.dispatcher = "absent".into();
    assert!(team.validate().is_err());
    let missing = setup.dir.path().join("missing").display().to_string();
    for args in [
        vec!["team"],
        vec!["team", "other"],
        vec!["team", "stop"],
        vec!["team", "bind", "/x"],
        vec!["team", "start", "/x"],
        vec!["team", "bind", &missing, "worker"],
        vec!["team", "stop", &missing],
        vec!["team", "start", &missing, &missing],
    ] {
        assert!(!crewmoor_cli(&args).status.success(), "{args:?}");
    }
    // A team directory whose roles never launched stops cleanly without native calls.
    let dir = setup.dir.path().join("teams/never");
    fs::create_dir_all(dir.join("roles")).unwrap();
    fs::write(
        dir.join("team.json"),
        serde_json::to_vec(&setup.team()).unwrap(),
    )
    .unwrap();
    let output = crewmoor_cli(&["team", "stop", dir.to_str().unwrap()]);
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["roles"][0]["result"], "not-launched");
}
/// TUI teams have no App layout; reading one is a test failure.
fn no_layout(_: &crewmoor::app::Binding) -> crewmoor::Result<Value> {
    Err("TUI team must not read an App layout".into())
}
fn crewmoor_cli(args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn host_mode_never_stops_the_server_while_private_tui_is_unchanged() {
    let setup = Setup::new();
    let (dir, mut cfg, fake) = common::setup(Runtime::Tui);
    cfg.host_spec = Some(crewmoor::host::spec::HostConfig::HerdrTui {
        host: Some(Host {
            socket: setup.socket.clone(),
            server_version: "0.9.4".into(),
            workspace_id: None,
        }),
        workspace_label: None,
        team_workspace: None,
    });
    let root = dir
        .path()
        .join("a-long-state-root-that-would-not-fit-a-private-socket");
    let mut r = engine::launch(cfg.clone(), &root, &fake).unwrap();
    assert_eq!(r.session, "host");
    engine::stop(&mut r, &fake).unwrap();
    assert_eq!(r.phase, crewmoor::record::Phase::TargetStoppedHostRetained);
    assert!(!*fake.stopped.borrow());
    let mut wrong = cfg.clone();
    wrong.host_spec = Some(crewmoor::host::spec::HostConfig::HerdrTui {
        host: Some(Host {
            socket: dir.path().join("other.sock"),
            server_version: "0.9.4".into(),
            workspace_id: None,
        }),
        workspace_label: None,
        team_workspace: None,
    });
    let other = UnixListener::bind(dir.path().join("other.sock")).unwrap();
    let fake = common::Fake::default();
    *fake.reported_socket.borrow_mut() = Some(setup.socket.clone());
    let error = engine::launch(wrong, &dir.path().join("w"), &fake).unwrap_err();
    assert!(error.to_string().contains("socket"));
    drop(other);
    let mut core = cfg;
    core.runtime = Runtime::Core;
    assert!(core.validate().is_err());
    let (_dir, r, fake) = common::launch(Runtime::Tui);
    assert!(r.server_owned);
    assert!(!fake.calls.borrow().iter().flatten().any(|a| a == "--env"));
}

#[test]
fn all_agents_accept_the_same_initial_prompt_limits_and_keep_argument_whitelists() {
    let (_dir, mut cfg, _fake) = common::setup(Runtime::Tui);
    for agent in [AgentKind::Codex, AgentKind::Claude, AgentKind::OpenCode] {
        cfg.agent = agent;
        for prompt in [
            "初始化：\"中文\" '引号' \\路径 $(literal) `literal`".into(),
            "x".repeat(4096),
            format!("{}x", "中".repeat(1365)),
        ] {
            cfg.initial_prompt = Some(prompt.clone());
            cfg.validate().unwrap();
            assert_eq!(cfg.argv().last(), Some(&prompt));
        }
        for bad in [
            "".into(),
            "  ".into(),
            "\u{3000}".into(),
            "--yolo".into(),
            "line\nbreak".into(),
            "a\rb".into(),
            "a\tb".into(),
            "a\0b".into(),
            "a\u{7f}b".into(),
            "a\u{85}b".into(),
            "x".repeat(4097),
            format!("{}xy", "中".repeat(1365)),
            "中".repeat(1366),
        ] {
            cfg.initial_prompt = Some(bad.clone());
            assert!(cfg.validate().is_err(), "{:?}: {bad:?}", cfg.agent);
        }
        cfg.initial_prompt = None;
        cfg.validate().unwrap();
        assert!(!cfg.argv().contains(&"--prompt".into()));
        assert!(config::validate_args(&cfg.agent, &strings(&["first task"])).is_err());
        assert!(config::validate_args(&cfg.agent, &strings(&["--prompt", "task"])).is_err());
        assert!(config::validate_args(&cfg.agent, &strings(&["-p", "task"])).is_err());
    }
    assert!(config::validate_args(&AgentKind::Claude, &strings(&["--model", "m"])).is_ok());
    assert!(config::validate_args(&AgentKind::Claude, &strings(&["--no-daemon"])).is_err());
    assert!(
        config::validate_args(
            &AgentKind::Claude,
            &strings(&["--dangerously-skip-permissions"])
        )
        .is_ok()
    );
    assert!(
        config::validate_args(
            &AgentKind::Claude,
            &strings(&["--settings", "{\"key\":\"val\"}"])
        )
        .is_ok()
    );
    assert!(config::validate_args(&AgentKind::Claude, &strings(&["--settings"])).is_err());
    assert!(
        config::validate_args(&AgentKind::Claude, &strings(&["--add-dir", "/tmp/batch"])).is_ok()
    );
    assert!(
        config::validate_args(
            &AgentKind::Claude,
            &strings(&["--add-dir", "relative/path"])
        )
        .is_err()
    );
    for ok_args in [
        &["-a", "on-request", "--sandbox", "danger-full-access"][..],
        &["--ask-for-approval", "never", "-s", "workspace-write"],
        &["-s", "read-only"],
    ] {
        assert!(config::validate_args(&AgentKind::Codex, &strings(ok_args)).is_ok());
    }
    for bad_args in [
        &["-a"][..],
        &["-a", "unknown"],
        &["--ask-for-approval", "always"],
        &["-s"],
        &["--sandbox", "full"],
    ] {
        assert!(config::validate_args(&AgentKind::Codex, &strings(bad_args)).is_err());
    }
}

#[test]
fn native_startup_argv_preserves_optional_text_for_all_agents_and_runtimes() {
    for runtime in [Runtime::Tui, Runtime::Core] {
        for agent in [AgentKind::Codex, AgentKind::Claude, AgentKind::OpenCode] {
            for prompt in [None, Some("初始化：\"中文\" '引号' \\路径 $(literal)")] {
                check_startup_argv(runtime.clone(), agent.clone(), prompt);
            }
        }
    }
}
fn check_startup_argv(runtime: Runtime, agent: AgentKind, prompt: Option<&str>) {
    let (dir, mut cfg, _fake) = common::setup(runtime.clone());
    cfg.agent = agent.clone();
    cfg.initial_prompt = prompt.map(String::from);
    let mut record = Record::prepare(cfg, &dir.path().join("i")).unwrap();
    record.handle = Some("returned-pane".into());
    let args = match runtime {
        Runtime::Tui => crewmoor::tui::launch_args(&record).unwrap(),
        Runtime::Core => crewmoor::core::launch_args(&record).unwrap(),
        Runtime::Orca => unreachable!(),
    };
    let boundary = args.iter().position(|arg| arg == "--").unwrap();
    let launched = &args[boundary + 1..];
    let expected = expected_startup_argv(&record, prompt);
    if runtime == Runtime::Core && agent == AgentKind::OpenCode {
        assert!(launched.ends_with(&expected));
    } else {
        assert_eq!(launched, expected);
    }
    let inner = record.config.argv();
    let prompt_flags = usize::from(agent == AgentKind::OpenCode && prompt.is_some());
    assert_eq!(
        inner.iter().filter(|arg| *arg == "--prompt").count(),
        prompt_flags
    );
    if let Some(prompt) = prompt {
        assert_eq!(inner.iter().filter(|arg| arg.as_str() == prompt).count(), 1);
    }
}
fn expected_startup_argv(record: &Record, prompt: Option<&str>) -> Vec<String> {
    let mut expected = Vec::new();
    match (&record.config.runtime, &record.config.agent) {
        (Runtime::Tui, AgentKind::OpenCode) => expected.push("--standalone".into()),
        (Runtime::Core, AgentKind::OpenCode) => {
            expected.push(
                crewmoor::opencode::prepare::alias(record)
                    .display()
                    .to_string(),
            );
            if let Some(prompt) = prompt {
                expected.extend(["--prompt".into(), prompt.into()]);
            }
        }
        (Runtime::Core, agent) => {
            expected.push(FIXTURE.into());
            if *agent == AgentKind::Codex {
                expected.push("--no-daemon".into());
            }
            expected.extend(prompt.map(String::from));
        }
        _ => expected.extend(prompt.map(String::from)),
    }
    expected
}

#[test]
fn core_markers_need_an_app_target_and_travel_in_the_terminal_env_field() {
    let (dir, mut cfg, fake) = common::setup(Runtime::Core);
    cfg.feedback_instance = Some(uuid());
    assert!(cfg.validate().is_err());
    cfg.host_spec = Some(crewmoor::host::spec::HostConfig::HerdrCore {
        app: Some(crewmoor::app::Binding {
            session: "app-stable".into(),
            socket: dir.path().join("existing.sock"),
            core_id: "own-core".into(),
            machine: "user-machine".into(),
            space_id: Some("user-machine/sp-existing".into()),
            tab_id: Some("tb-existing".into()),
        }),
        app_target: None,
        team_project: None,
    });
    cfg.validate().unwrap();
    cfg.feedback_instance = Some("not-a-uuid".into());
    assert!(cfg.validate().is_err());
    let instance = uuid();
    cfg.feedback_instance = Some(instance.clone());
    let r = Record::prepare(cfg, &dir.path().join("i")).unwrap();
    let args = crewmoor::core::launch_args(&r).unwrap();
    let (_, params) = crewmoor::app::request(&r, &args).unwrap();
    assert_eq!(params["env"], json!({INSTANCE_ENV: instance}));
    drop(fake);
}
fn uuid() -> String {
    "0123456789abcdef0123456789abcdef".into()
}
#[test]
fn role_names_are_checked_before_any_write_and_again_when_loading() {
    let setup = Setup::new();
    let outside = setup.base().join("outside-team");
    for bad in [
        outside.display().to_string(),
        "..".into(),
        "a/b".into(),
        "Lead".into(),
    ] {
        let mut cfg = setup.team();
        cfg.roles[1].role = bad.clone();
        cfg.dispatcher = bad.clone();
        let result = team::start(cfg, setup.dir.path(), &mut no_layout, &mut |_, _| {
            Err("an invalid role must never reach launch".into())
        });
        assert!(result.is_err(), "{bad}");
        assert!(!setup.dir.path().join("teams").exists(), "{bad}");
        assert!(!outside.exists());
    }
    // A tampered snapshot is refused by bind and stop before any role path is used.
    let mut team = serde_json::to_value(setup.team()).unwrap();
    team["roles"][0]["role"] = json!(outside);
    let dir = setup.dir.path().join("teams/tampered");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("team.json"), team.to_string()).unwrap();
    assert!(team::bind(&dir, "lead", &Native).is_err());
    let mut visited = Vec::new();
    let stopped = team::stop(&dir, &mut |root| {
        visited.push(root.to_path_buf());
        Record::load(root)
    });
    assert!(stopped.is_err());
    assert!(visited.is_empty());
}
#[test]
fn hook_session_change_halts_messages_without_a_container_session() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    team::bind(&setup.team_dir(), "worker", &Native).unwrap();
    let path = setup.team_dir().join("roles/worker/binding.json");
    let saved = fs::read(&path).unwrap();
    let binding: Binding = serde_json::from_slice(&saved).unwrap();
    let request = Message {
        id: "after-clear".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "must not reach the new session".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    // A rejected explicit report alone is not a Hook session fact.
    let report = feedback::report(
        &binding.config.feedback_registry,
        &setup.instance("worker"),
        "other",
        "agent",
        "progress",
        "x",
    );
    assert!(report.is_err());
    assert!(message::send(&binding, &request, &Native).is_ok());
    fs::remove_file(setup.socket.with_extension("submitted")).unwrap();
    // Same Codex process, no container session: the Hook's rejection fact halts routing.
    assert!(!setup.session_start("worker", AgentKind::Codex, "after-clear", "clear"));
    let error = message::send(&binding, &request, &Native)
        .unwrap_err()
        .to_string();
    assert!(error.contains("team halted"));
    assert!(!setup.socket.with_extension("submitted").exists());
    let reverse = Message {
        from: "worker".into(),
        to: "lead".into(),
        ..request
    };
    assert!(message::send(&binding, &reverse, &Native).is_err());
    assert_eq!(fs::read(&path).unwrap(), saved);
    let registry = setup.base().join("registry");
    let path = setup.team_dir().join("roles/worker/context.json");
    let context: feedback::Context = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let session = feedback::registered_session(&registry, &context).unwrap();
    assert_eq!(session.as_deref(), Some("worker-session"));
}
#[test]
fn a_new_binding_is_refused_once_the_hook_reported_a_changed_session() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    assert!(!setup.session_start("worker", AgentKind::Codex, "after-clear", "clear"));
    let error = team::bind(&setup.team_dir(), "worker", &Native).unwrap_err();
    assert!(error.to_string().contains("team halted"));
    assert!(!setup.team_dir().join("roles/worker/binding.json").exists());
}
/// Bound team whose worker has no container session; returns the worker's journal root.
fn bound(setup: &Setup) -> (Binding, std::path::PathBuf) {
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    team::bind(&setup.team_dir(), "worker", &Native).unwrap();
    let path = setup.team_dir().join("roles/worker/binding.json");
    let binding = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let root = setup.base().join("registry/instances");
    (binding, root.join(setup.instance("worker")))
}
fn request(id: &str) -> Message {
    Message {
        id: id.into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "same registered session".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    }
}
#[test]
fn the_session_check_reads_while_a_hook_append_holds_the_journal_lock() {
    let setup = Setup::new();
    let (binding, root) = bound(&setup);
    let held = crewmoor::record::Lock::take(&root).unwrap();
    message::send(&binding, &request("during-hook"), &Native).unwrap();
    assert!(crewmoor::record::Lock::take(&root).is_err());
    drop(held);
    let reacquired = crewmoor::record::Lock::take(&root).unwrap();
    drop(reacquired);
}
#[test]
fn a_hook_append_during_the_session_check_is_recorded_and_seen() {
    use std::process::Command;
    let setup = Setup::new();
    let (binding, root) = bound(&setup);
    let journal = root.join("events.jsonl");
    let saved = fs::read(&journal).unwrap();
    fs::remove_file(&journal).unwrap();
    // A FIFO holds the check inside its journal read until the Hook's append arrives.
    assert!(
        Command::new("mkfifo")
            .arg(&journal)
            .status()
            .unwrap()
            .success()
    );
    let registry = setup.base().join("registry");
    let path = setup.team_dir().join("roles/worker/context.json");
    let context: feedback::Context = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let reader = std::thread::spawn(move || {
        feedback::require_unchanged(&registry, &context).map_err(|e| e.to_string())
    });
    let input = json!({"session_id":"after-clear","cwd":setup.base(),
        "hook_event_name":"SessionStart","source":"clear"});
    let registry = setup.base().join("registry");
    let bytes = serde_json::to_vec(&input).unwrap();
    let hook = feedback::ingest(
        &registry,
        &setup.instance("worker"),
        &AgentKind::Codex,
        &bytes,
    );
    let hook = hook.unwrap_err().to_string();
    if !hook.contains("rejection recorded") {
        // The Hook was refused before writing: release the waiting reader, then fail.
        drop(fs::OpenOptions::new().write(true).open(&journal).unwrap());
    }
    let checked = reader.join().unwrap();
    assert!(hook.contains("rejection recorded"), "{hook}");
    assert!(checked.unwrap_err().contains("team halted"));
    fs::remove_file(&journal).unwrap();
    fs::write(&journal, saved).unwrap();
    assert!(!setup.session_start("worker", AgentKind::Codex, "after-clear", "clear"));
    let error = message::send(&binding, &request("after-clear"), &Native).unwrap_err();
    assert!(error.to_string().contains("team halted"));
}
#[test]
fn the_session_check_skips_an_unfinished_last_line_but_not_corrupt_records() {
    use std::io::Write;
    let setup = Setup::new();
    let (_binding, root) = bound(&setup);
    let registry = setup.base().join("registry");
    let path = setup.team_dir().join("roles/worker/context.json");
    let context: feedback::Context = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let journal = root.join("events.jsonl");
    let append = |bytes: &[u8]| {
        let mut file = fs::OpenOptions::new().append(true).open(&journal).unwrap();
        file.write_all(bytes).unwrap();
    };
    append(br#"{"received_ms":1,"source":"session-rejec"#);
    feedback::require_unchanged(&registry, &context).unwrap();
    append(
        b"ted\",\"event\":\"SessionStart\",\"native_session_id\":\"x\",\
\"native\":{\"from\":\"native-hook\"},\"summary\":null}\n{\"partial\":",
    );
    let error = feedback::require_unchanged(&registry, &context).unwrap_err();
    assert!(error.to_string().contains("team halted"));
    append(b"1}\nnot json\n");
    let error = feedback::require_unchanged(&registry, &context).unwrap_err();
    assert!(!error.to_string().contains("team halted"));
    fs::remove_file(&journal).unwrap();
    fs::create_dir(&journal).unwrap();
    assert!(feedback::require_unchanged(&registry, &context).is_err());
}
#[test]
fn the_hook_halt_is_reported_before_a_changed_container_session() {
    let setup = Setup::new();
    let (binding, _root) = bound(&setup);
    assert!(!setup.session_start("worker", AgentKind::Codex, "after-clear", "clear"));
    // Herdr reports the new session too, as it does after a real /clear.
    let path = setup.socket.with_extension("json");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let pane = setup.fakes[1].pane_id();
    state[&pane]["agent_session"] = json!({"kind":"id","value":"after-clear"});
    fs::write(&path, state.to_string()).unwrap();
    let error = message::send(&binding, &request("after-clear"), &Native).unwrap_err();
    let error = error.to_string();
    assert!(error.contains("team halted"), "{error}");
    assert!(!error.contains("native session changed"), "{error}");
    assert!(!setup.socket.with_extension("submitted").exists());
}

#[test]
fn start_with_stagger_paces_only_subsequent_antigravity_roles() {
    let dir = common::directory();
    let socket = dir.path().join("herdr.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let base = dir.path().canonicalize().unwrap();
    let text = format!(
        r#"team = "stagger"
task = "issue-83"
runtime = "tui"
runtime_binary = "{FIXTURE}"
runtime_version = "herdr 0.9.5"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "dispatcher"
[host]
socket = "{socket}"
server_version = "0.9.4"
[[roles]]
role = "dispatcher"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
[[roles]]
role = "dev"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
[[roles]]
role = "audit"
cwd = "{base}"
agent = "codex"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
agent_args = ["--no-alt-screen"]
[[roles]]
role = "release"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
"#,
        base = base.display(),
        socket = socket.display(),
    );
    let team: team::Team = toml::from_str(&text).unwrap();
    let events = std::cell::RefCell::new(Vec::new());
    let mut fakes: Vec<_> = (0..4)
        .map(|index| {
            let mut fake = common::Fake::default();
            fake.index = index;
            fake
        })
        .collect();
    let mut next = 0;
    let gap = std::time::Duration::from_millis(2000);
    team::start_with_stagger(
        team,
        &base.join("state"),
        gap,
        &mut |d| events.borrow_mut().push(format!("pause:{}", d.as_millis())),
        &mut |_| unreachable!(),
        &mut |config, root| {
            events.borrow_mut().push(format!("launch:{}", config.role));
            let fake = &mut fakes[next];
            next += 1;
            engine::launch(config, root, fake)
        },
    )
    .unwrap();
    assert_eq!(
        *events.borrow(),
        [
            "launch:dispatcher",
            "pause:2000",
            "launch:dev",
            "launch:audit",
            "pause:2000",
            "launch:release",
        ]
    );
}

#[test]
fn start_with_pacing_defers_antigravity_initial_prompt_and_delivers_once() {
    let dir = common::directory();
    let socket = dir.path().join("herdr.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let base = dir.path().canonicalize().unwrap();
    let text = format!(
        r#"team = "deferred"
task = "issue-87"
runtime = "tui"
runtime_binary = "{FIXTURE}"
runtime_version = "herdr 0.9.5"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "dispatcher"
[host]
socket = "{socket}"
server_version = "0.9.4"
[[roles]]
role = "dispatcher"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
initial_prompt = "init-dispatcher"
[[roles]]
role = "dev"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
initial_prompt = "init-dev"
[[roles]]
role = "audit"
cwd = "{base}"
agent = "codex"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
agent_args = ["--no-alt-screen"]
initial_prompt = "init-audit"
[[roles]]
role = "release"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
initial_prompt = "init-release"
"#,
        base = base.display(),
        socket = socket.display(),
    );
    let team: team::Team = toml::from_str(&text).unwrap();
    let events = std::cell::RefCell::new(Vec::new());
    let now_base = std::time::Instant::now();
    let elapsed_ms = std::cell::Cell::new(0u64);
    let mut fakes: Vec<_> = (0..4)
        .map(|index| {
            let mut fake = common::Fake::default();
            fake.index = index;
            fake
        })
        .collect();
    let mut next = 0;
    let mut clock = team::Clock {
        now: || now_base + std::time::Duration::from_millis(elapsed_ms.get()),
        pause: |d: std::time::Duration| {
            let ms = d.as_millis() as u64;
            elapsed_ms.set(elapsed_ms.get() + ms);
            events.borrow_mut().push(format!("pause:{ms}"));
        },
    };
    let result = team::start_with_pacing(
        team,
        &base.join("state"),
        team::AntigravityPacing {
            start_stagger: std::time::Duration::from_millis(2000),
            prompt_delay: std::time::Duration::from_millis(10_000),
        },
        &mut clock,
        &mut |_| unreachable!(),
        &mut |config, root| {
            events.borrow_mut().push(format!(
                "launch:{}:defer={}",
                config.role, config.defer_initial_prompt
            ));
            let fake = &mut fakes[next];
            next += 1;
            engine::launch(config, root, fake)
        },
        &mut |record, prompt| {
            events
                .borrow_mut()
                .push(format!("send:{}:{prompt}", record.config.role));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        *events.borrow(),
        [
            "launch:dispatcher:defer=true",
            "pause:2000",
            "launch:dev:defer=true",
            "launch:audit:defer=false",
            "pause:2000",
            "launch:release:defer=true",
            "pause:6000",
            "send:dispatcher:init-dispatcher",
            "pause:2000",
            "send:dev:init-dev",
            "pause:2000",
            "send:release:init-release",
        ]
    );
    // Antigravity roles omitted --prompt-interactive from launch argv; Codex kept its prompt.
    for idx in [0usize, 1, 3] {
        let calls = fakes[idx].calls.borrow();
        let start_call = calls
            .iter()
            .find(|c| c.starts_with(&["agent".into(), "start".into()]))
            .unwrap();
        assert!(
            !start_call.iter().any(|a| a == "--prompt-interactive"),
            "{start_call:?}"
        );
    }
    let audit_calls = fakes[2].calls.borrow();
    let audit_start = audit_calls
        .iter()
        .find(|c| c.starts_with(&["agent".into(), "start".into()]))
        .unwrap();
    assert_eq!(audit_start.last().map(String::as_str), Some("init-audit"));

    let roles = result["roles"].as_array().unwrap();
    assert_eq!(roles[0]["initial_prompt_delivery"], "deferred-accepted");
    assert_eq!(roles[1]["initial_prompt_delivery"], "deferred-accepted");
    assert!(roles[2].get("initial_prompt_delivery").is_none());
    assert_eq!(roles[3]["initial_prompt_delivery"], "deferred-accepted");
}

#[test]
fn start_with_pacing_surfaces_deferred_delivery_error_without_retry() {
    let dir = common::directory();
    let socket = dir.path().join("herdr.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let base = dir.path().canonicalize().unwrap();
    let text = format!(
        r#"team = "defer-fail"
task = "issue-87"
runtime = "tui"
runtime_binary = "{FIXTURE}"
runtime_version = "herdr 0.9.5"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "dispatcher"
[host]
socket = "{socket}"
server_version = "0.9.4"
[[roles]]
role = "dispatcher"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
initial_prompt = "init-dispatcher"
[[roles]]
role = "dev"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
initial_prompt = "init-dev"
"#,
        base = base.display(),
        socket = socket.display(),
    );
    let team: team::Team = toml::from_str(&text).unwrap();
    let now_base = std::time::Instant::now();
    let sends = std::cell::Cell::new(0usize);
    let mut fakes: Vec<_> = (0..2)
        .map(|index| {
            let mut fake = common::Fake::default();
            fake.index = index;
            fake
        })
        .collect();
    let mut next = 0;
    let mut clock = team::Clock {
        now: || now_base + std::time::Duration::from_secs(20),
        pause: |_: std::time::Duration| {},
    };
    let err = team::start_with_pacing(
        team,
        &base.join("state"),
        team::AntigravityPacing {
            start_stagger: std::time::Duration::ZERO,
            prompt_delay: std::time::Duration::from_millis(10_000),
        },
        &mut clock,
        &mut |_| unreachable!(),
        &mut |config, root| {
            let fake = &mut fakes[next];
            next += 1;
            engine::launch(config, root, fake)
        },
        &mut |_, _| {
            sends.set(sends.get() + 1);
            Err("simulated send failure".into())
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("role dispatcher deferred initial_prompt delivery failed"),
        "{msg}"
    );
    assert!(msg.contains("simulated send failure"), "{msg}");
    assert_eq!(sends.get(), 1);
}

fn assert_static_rejection(
    case: &str,
    expected_subject: &str,
    expected_reason: &str,
    mutate: impl FnOnce(&Setup, &mut team::Team),
) {
    let setup = Setup::new();
    let mut team = setup.team();
    assert_eq!(team.roles[0].role, "worker");
    mutate(&setup, &mut team);

    let mut version_calls = 0usize;
    let pre_err = team::preflight(&team, &mut |_| {
        version_calls += 1;
        Ok("1.2.3".into())
    })
    .unwrap_err()
    .to_string();
    assert!(pre_err.contains(expected_subject), "{case}: {pre_err}");
    assert!(pre_err.contains(expected_reason), "{case}: {pre_err}");
    assert_eq!(
        version_calls, 0,
        "{case}: preflight must fail before version queries"
    );

    let mut launched = 0usize;
    let start_err = team::start(team, setup.dir.path(), &mut no_layout, &mut |_, _| {
        launched += 1;
        unreachable!("static error must never reach launch")
    })
    .unwrap_err()
    .to_string();
    assert!(start_err.contains(expected_subject), "{case}: {start_err}");
    assert!(start_err.contains(expected_reason), "{case}: {start_err}");
    assert!(
        !start_err.contains("already launched"),
        "{case}: must not partially launch dispatcher: {start_err}"
    );
    assert_eq!(launched, 0, "{case}");
    assert!(
        !setup.team_dir().exists(),
        "{case}: team dir must not be created"
    );
    assert!(
        !setup.dir.path().join("registry").exists(),
        "{case}: feedback registry must not be created"
    );
    assert!(
        setup.fakes.iter().all(|f| f.calls.borrow().is_empty()),
        "{case}: no native container calls allowed"
    );
}

#[test]
fn team_preflight_and_start_reject_invalid_worker_static_config_before_any_write_or_launch() {
    assert_static_rejection(
        "newline-prompt",
        "role worker",
        "initial prompt",
        |_, team| {
            team.roles[0].initial_prompt = Some("line1\nline2".into());
        },
    );
    assert_static_rejection(
        "illegal-arg",
        "role worker",
        "unsupported argument",
        |_, team| {
            team.roles[0].agent_args = vec!["--invented-flag".into()];
        },
    );
    assert_static_rejection(
        "missing-cwd",
        "role worker",
        "cwd is not a directory",
        |setup, team| {
            team.roles[0].cwd = setup.dir.path().join("missing-dir");
        },
    );
    assert_static_rejection(
        "bad-agent-version",
        "role worker",
        "invalid feedback identifier",
        |_, team| {
            team.roles[0].agent_version = Some("bad\nversion".into());
        },
    );
    assert_static_rejection(
        "missing-agent-executable",
        "role worker",
        "missing or not executable",
        |setup, team| {
            team.roles[0].agent_executable = setup.dir.path().join("missing-codex");
        },
    );
    assert_static_rejection(
        "wrong-opencode-options",
        "role worker",
        "opencode options",
        |_, team| {
            team.roles[0].opencode =
                Some(serde_json::from_value(json!({"agent": "build"})).unwrap());
        },
    );
    assert_static_rejection(
        "bad-worker-label",
        "role worker",
        "label invalid",
        |_, team| {
            team.roles[0].label = Some("bad\nlabel".into());
        },
    );
    assert_static_rejection(
        "tui-worker-tab-id",
        "role worker",
        "tab_id needs runtime=core",
        |_, team| {
            team.roles[0].host_placement =
                Some(crewmoor::host::spec::RoleHostPlacement::HerdrCore {
                    tab_id: Some("tb-worker".into()),
                });
        },
    );
    assert_static_rejection(
        "bad-role-name",
        "\"Bad_Worker\"",
        "name invalid",
        |_, team| {
            team.roles[0].role = "Bad_Worker".into();
        },
    );
    assert_static_rejection(
        "bad-workspace-label",
        "workspace_label invalid",
        "control",
        |_, team| {
            let host = team.tui_host().cloned();
            team.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
                host,
                workspace_label: Some("bad\nws".into()),
            });
        },
    );

    // Valid config passes preflight version check and preserves dispatcher-first launch order.
    let setup = Setup::new();
    let mut same_version = setup.team();
    same_version.runtime_version = "fixture 1".into();
    team::preflight(&same_version, &mut |_| Ok("fixture 1".into())).unwrap();

    // Valid OpenCode passes preflight without static version prefix gate (omitted or legacy string).
    let mut opencode_v2 = setup.team();
    opencode_v2.runtime_version = "opencode v2.2.5".into();
    opencode_v2.roles[0].agent = AgentKind::OpenCode;
    opencode_v2.roles[0].agent_args.clear();
    opencode_v2.roles[0].agent_version = None;
    opencode_v2.roles[1].agent_version = Some("1.2.3".into());
    team::preflight(&opencode_v2, &mut |_| Ok("opencode v2.2.5".into())).unwrap();

    let mut order = Vec::new();
    let mut next = 0;
    team::start(
        same_version,
        setup.dir.path(),
        &mut no_layout,
        &mut |cfg, root| {
            order.push(cfg.role.clone());
            let fake = &setup.fakes[next];
            next += 1;
            engine::launch(cfg, root, fake)
        },
    )
    .unwrap();
    assert_eq!(order, vec!["lead", "worker"]);
}

#[test]
fn team_start_with_pacing_rejects_invalid_worker_initial_prompt_even_when_deferred() {
    let dir = common::directory();
    let socket = dir.path().join("herdr.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let base = dir.path().canonicalize().unwrap();
    let state = base.join("state");
    let text = format!(
        r#"team = "defer-preflight"
task = "issue-109"
runtime = "tui"
runtime_binary = "{FIXTURE}"
runtime_version = "herdr 0.9.5"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "dispatcher"
[host]
socket = "{socket}"
server_version = "0.9.4"
[[roles]]
role = "dispatcher"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
initial_prompt = "init-dispatcher"
[[roles]]
role = "worker"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
initial_prompt = "valid-placeholder"
"#,
        base = base.display(),
        socket = socket.display(),
    );
    let mut invalid: team::Team = toml::from_str(&text).unwrap();
    invalid.roles[1].initial_prompt = Some("line1\nline2".into());
    let now_base = std::time::Instant::now();
    let mut clock = team::Clock {
        now: || now_base,
        pause: |_: std::time::Duration| {},
    };
    let mut launched = 0usize;
    let err = team::start_with_pacing(
        invalid,
        &state,
        team::AntigravityPacing {
            start_stagger: std::time::Duration::from_millis(100),
            prompt_delay: std::time::Duration::from_millis(10_000),
        },
        &mut clock,
        &mut no_layout,
        &mut |_, _| {
            launched += 1;
            unreachable!("invalid deferred worker prompt must fail before any launch")
        },
        &mut |_, _| unreachable!(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("role worker"), "{err}");
    assert!(err.contains("initial prompt"), "{err}");
    assert_eq!(launched, 0);
    assert!(!state.join("teams/defer-preflight").exists());
    assert!(!base.join("registry").exists());

    // Valid edited config succeeds and preserves deferred initial_prompt delivery.
    let valid: team::Team = toml::from_str(&text).unwrap();
    let mut fakes: Vec<_> = (0..2)
        .map(|index| {
            let mut fake = common::Fake::default();
            fake.index = index;
            fake
        })
        .collect();
    let mut next = 0;
    let mut delivered = Vec::new();
    let mut ok_clock = team::Clock {
        now: || now_base + std::time::Duration::from_secs(20),
        pause: |_: std::time::Duration| {},
    };
    let result = team::start_with_pacing(
        valid,
        &state,
        team::AntigravityPacing {
            start_stagger: std::time::Duration::ZERO,
            prompt_delay: std::time::Duration::from_millis(10_000),
        },
        &mut ok_clock,
        &mut no_layout,
        &mut |config, root| {
            let fake = &mut fakes[next];
            next += 1;
            engine::launch(config, root, fake)
        },
        &mut |record, prompt| {
            delivered.push((record.config.role.clone(), prompt.to_string()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        delivered,
        vec![
            ("dispatcher".into(), "init-dispatcher".into()),
            ("worker".into(), "valid-placeholder".into()),
        ]
    );
    assert_eq!(
        result["roles"][1]["initial_prompt_delivery"],
        "deferred-accepted"
    );
}

#[test]
fn team_start_keeps_launched_dispatcher_record_and_safe_stop_on_runtime_worker_failure() {
    let setup = Setup::new();
    *setup.fakes[1].fail.borrow_mut() = true;
    let error = setup.start().unwrap_err().to_string();
    assert!(error.contains("role worker start failed"), "{error}");
    assert!(error.contains("already launched: [lead]"), "{error}");
    let dir = setup.team_dir();
    assert!(dir.join("roles/lead/launch/record.json").exists());
    assert!(dir.join("roles/worker/context.json").exists());
    let stopped = setup.stop().unwrap();
    // Workers stop first, dispatcher stops last (#140).
    assert_eq!(stopped["roles"][0]["role"], "worker");
    assert_eq!(stopped["roles"][1]["role"], "lead");
    assert_eq!(
        stopped["roles"][1]["result"],
        "target-stopped-host-retained"
    );
    assert!(setup.socket.exists());
}

#[test]
fn team_bind_publish_failure_leaves_no_partial_binding_and_preserves_existing() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    let registry = setup.base().join("registry");
    let worker_id = setup.instance("worker");
    let lead_id = setup.instance("lead");
    let worker_ref = registry
        .join("instances")
        .join(&worker_id)
        .join("binding-ref.json");
    let lead_sentinel = registry.join("instances").join(&lead_id).join("other.txt");
    fs::write(&lead_sentinel, b"untouched").unwrap();
    let binding_path = setup.team_dir().join("roles/worker/binding.json");

    // 1. Blocked binding-ref.json (empty dir) must never leave a dispatchable binding.json.
    fs::create_dir(&worker_ref).unwrap();
    let err = team::bind(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("binding not written"), "{err}");
    assert!(
        !binding_path.exists(),
        "failed bind must not leave a usable binding.json"
    );
    fs::remove_dir(&worker_ref).unwrap();

    // 2. Second write failure (read-only role dir) rolls back newly created binding-ref.json.
    let role_dir = setup.team_dir().join("roles/worker");
    fs::set_permissions(&role_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let err = team::bind(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    fs::set_permissions(&role_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(err.contains("rolled back binding-ref"), "{err}");
    assert!(!binding_path.exists());
    assert!(
        !worker_ref.exists(),
        "failed second write must roll back newly created binding-ref.json"
    );
    assert_eq!(fs::read(&lead_sentinel).unwrap(), b"untouched");

    // 3. Recovery: normal team bind succeeds after clearing the obstacle, and forwards notices.
    team::bind(&setup.team_dir(), "worker", &Native).unwrap();
    assert!(binding_path.is_file());
    assert!(worker_ref.is_file());
    let saved_binding = fs::read(&binding_path).unwrap();
    let saved_ref = fs::read(&worker_ref).unwrap();
    let session_end = json!({
        "session_id": "worker-session",
        "cwd": setup.base(),
        "hook_event_name": "SessionEnd"
    });
    let outcome = feedback::process_hook_event(
        "codex",
        &registry,
        &worker_id,
        &serde_json::to_vec(&session_end).unwrap(),
        &Native,
    );
    assert!(outcome.recorded);
    assert!(
        outcome.forward_error.is_none(),
        "worker notice should forward through bound binding: {:?}",
        outcome.forward_error
    );
    assert!(setup.socket.with_extension("submitted").exists());

    // 4. Duplicate team bind is refused and preserves existing binding.json & binding-ref.json.
    let dup = team::bind(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(dup.contains("already exists; never overwritten"), "{dup}");
    assert_eq!(fs::read(&binding_path).unwrap(), saved_binding);
    assert_eq!(fs::read(&worker_ref).unwrap(), saved_ref);
    assert_eq!(fs::read(&lead_sentinel).unwrap(), b"untouched");

    // 5. Session change after failed bind is refused on retry; never auto-adopts new session.
    let changed = Setup::new();
    changed.start().unwrap();
    changed.native_state();
    assert!(changed.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(changed.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    let changed_ref = changed
        .base()
        .join("registry/instances")
        .join(changed.instance("worker"))
        .join("binding-ref.json");
    fs::create_dir(&changed_ref).unwrap();
    assert!(team::bind(&changed.team_dir(), "worker", &Native).is_err());
    fs::remove_dir(&changed_ref).unwrap();
    assert!(!changed.session_start("worker", AgentKind::Codex, "worker-session-new", "clear"));
    assert!(team::bind(&changed.team_dir(), "worker", &Native).is_err());
    assert!(
        !changed
            .team_dir()
            .join("roles/worker/binding.json")
            .exists()
    );
    assert!(!changed_ref.exists());
}

struct PostPromptHookTransport<F> {
    prompts: Cell<usize>,
    on_prompt: F,
}

impl<F> PostPromptHookTransport<F> {
    fn new(on_prompt: F) -> Self {
        Self {
            prompts: Cell::new(0),
            on_prompt,
        }
    }
}

impl<F: Fn()> message::Transport for PostPromptHookTransport<F> {
    fn call(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        let is_prompt = args.first().map(String::as_str) == Some("agent")
            && args.get(1).map(String::as_str) == Some("prompt");
        if is_prompt {
            self.prompts.set(self.prompts.get() + 1);
        }
        let value = Native.call(config, args)?;
        if is_prompt {
            (self.on_prompt)();
        }
        Ok(value)
    }
}

#[test]
fn tui_post_submit_recheck_reports_unconfirmed_on_session_change_and_keeps_halt_exception() {
    // Case 1: Receiver (Codex without container agent_session) changes session during prompt.
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    team::bind(&setup.team_dir(), "worker", &Native).unwrap();
    let binding: Binding = serde_json::from_slice(
        &fs::read(setup.team_dir().join("roles/worker/binding.json")).unwrap(),
    )
    .unwrap();
    let request = Message {
        id: "tui-race-receiver".into(),
        from: "lead".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "dispatch".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let receiver_race = PostPromptHookTransport::new(|| {
        assert!(!setup.session_start("worker", AgentKind::Codex, "worker-session-2", "clear"));
    });
    let err = message::send(&binding, &request, &receiver_race)
        .unwrap_err()
        .to_string();
    assert!(
        err.starts_with(message::SUBMISSION_UNCONFIRMED),
        "receiver session change during TUI prompt must be submission-unconfirmed: {err}"
    );
    assert!(err.contains("do not automatically resend"), "{err}");
    assert_eq!(receiver_race.prompts.get(), 1);
    assert!(
        !feedback::show(&setup.base().join("registry"), &setup.instance("worker")).unwrap()
            ["latest_session_rejection"]
            .is_null()
    );

    // Case 2: Halt notification keeps worker-skip exception when dispatcher is unchanged.
    let halt = Message {
        id: "tui-halt-ok".into(),
        from: "worker".into(),
        to: "lead".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "halt: session-rejected".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    let halt_ok = PostPromptHookTransport::new(|| {});
    let receipt = message::send_halt_to_dispatcher(&binding, &halt, &halt_ok).unwrap();
    assert_eq!(receipt.transport, "accepted");
    assert_eq!(halt_ok.prompts.get(), 1);

    // Case 3: Halt notification still detects dispatcher session change during prompt.
    let halt_race = PostPromptHookTransport::new(|| {
        assert!(!setup.session_start("lead", AgentKind::Claude, "lead-session-2", "clear"));
    });
    let halt_err = message::send_halt_to_dispatcher(&binding, &halt, &halt_race)
        .unwrap_err()
        .to_string();
    assert!(
        halt_err.starts_with(message::SUBMISSION_UNCONFIRMED),
        "dispatcher change during halt prompt must be submission-unconfirmed: {halt_err}"
    );
    assert!(
        halt_err.contains("do not automatically resend"),
        "{halt_err}"
    );
    assert_eq!(halt_race.prompts.get(), 1);

    // Case 4: Sender (Claude lead) changes session during normal TUI prompt.
    let sender_setup = Setup::new();
    sender_setup.start().unwrap();
    sender_setup.native_state();
    assert!(sender_setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(sender_setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    team::bind(&sender_setup.team_dir(), "worker", &Native).unwrap();
    let sender_binding: Binding = serde_json::from_slice(
        &fs::read(sender_setup.team_dir().join("roles/worker/binding.json")).unwrap(),
    )
    .unwrap();
    let sender_race = PostPromptHookTransport::new(|| {
        assert!(!sender_setup.session_start("lead", AgentKind::Claude, "lead-session-2", "clear"));
    });
    let sender_err = message::send(&sender_binding, &request, &sender_race)
        .unwrap_err()
        .to_string();
    assert!(
        sender_err.starts_with(message::SUBMISSION_UNCONFIRMED),
        "sender session change during TUI prompt must be submission-unconfirmed: {sender_err}"
    );
    assert!(
        sender_err.contains("do not automatically resend"),
        "{sender_err}"
    );
    assert_eq!(sender_race.prompts.get(), 1);
}

fn record_stop(
    setup: &Setup,
    role: &str,
    kind: AgentKind,
    session: &str,
    fully_idle: Option<bool>,
) {
    let payload = if kind == AgentKind::Antigravity {
        let mut doc = json!({
            "conversationId": session,
            "cwd": setup.base(),
            "hookEventName": "Stop"
        });
        if let Some(idle) = fully_idle {
            doc["fullyIdle"] = json!(idle);
        }
        doc
    } else {
        json!({"session_id": session, "cwd": setup.base(), "hook_event_name": "Stop"})
    };
    let ok = feedback::ingest(
        &setup.base().join("registry"),
        &setup.instance(role),
        &kind,
        &serde_json::to_vec(&payload).unwrap(),
    )
    .is_ok();
    assert!(ok);
}

struct CompactFailTransport {
    prompts: std::cell::Cell<usize>,
    not_started: bool,
}
impl message::Transport for CompactFailTransport {
    fn call(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        if args.get(1).map(String::as_str) == Some("prompt") {
            self.prompts.set(self.prompts.get() + 1);
            if self.not_started {
                return Err(message::NotStarted.into());
            }
            return Err("synthetic compact transport failure".into());
        }
        Native.call(config, args)
    }
}

#[test]
fn team_compact_tui_accepts_idle_claude_codex_and_antigravity_and_keeps_binding() {
    // Claude (lead) and Codex (worker) on TUI.
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    record_stop(&setup, "lead", AgentKind::Claude, "lead-session", None);
    record_stop(&setup, "worker", AgentKind::Codex, "worker-session", None);

    let lead_res = team::compact(&setup.team_dir(), "lead", &Native).unwrap();
    assert_eq!(lead_res["transport"], "accepted");
    assert_eq!(lead_res["command"], "/compact");
    assert_eq!(lead_res["native_session"], "lead-session");
    let sent: Value =
        serde_json::from_slice(&fs::read(setup.socket.with_extension("submitted")).unwrap())
            .unwrap();
    assert_eq!(sent["args"][4], "/compact");

    // Public CLI `crewmoor team compact TEAM_DIR ROLE` on Codex worker.
    let cli = std::process::Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["team", "compact"])
        .arg(setup.team_dir())
        .arg("worker")
        .output()
        .unwrap();
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let cli_json: Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(cli_json["transport"], "accepted");
    assert_eq!(cli_json["role"], "worker");

    // Antigravity idle Stop (fullyIdle=true) succeeds and keeps fixed binding usable.
    let agy_setup = Setup::new();
    let binding = bind_antigravity(&agy_setup);
    record_stop(
        &agy_setup,
        "worker",
        AgentKind::Antigravity,
        "worker-session",
        Some(true),
    );
    let agy_res = team::compact(&agy_setup.team_dir(), "worker", &Native).unwrap();
    assert_eq!(agy_res["transport"], "accepted");
    assert_eq!(agy_res["command"], "/compact");
    // Simulate agy's real PreInvocation("/compact") + idle Stop("/compact") with same session.
    let pre = agy_hook::callback(
        &binding.config.feedback_registry,
        &binding.worker.context.instance,
        "worker-session",
        "/compact",
    );
    assert_eq!(pre, json!({}));
    record_stop(
        &agy_setup,
        "worker",
        AgentKind::Antigravity,
        "worker-session",
        Some(true),
    );
    let hook = agy_hook::HookTransport::new(&binding.worker.context.instance, "worker-session");
    let msg = request("after-compact");
    let receipt = message::send(&binding, &msg, &hook).unwrap();
    assert_eq!(receipt.transport, "hook-injected");
}

#[test]
fn team_compact_tui_rejects_unknown_working_halted_pending_opencode_and_missing_role() {
    let setup = Setup::new();
    let binding = bind_antigravity(&setup);
    let submitted = setup.socket.with_extension("submitted");

    // Missing team dir / missing role.
    assert!(team::compact(&setup.base().join("missing"), "worker", &Native).is_err());
    assert!(team::compact(&setup.team_dir(), "unknown-role", &Native).is_err());

    // State unknown (only SessionStart, no Stop yet).
    let err = team::compact(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not known to be idle"), "{err}");
    assert!(!submitted.exists());

    // Antigravity Stop with fullyIdle=false (working) -> rejected.
    record_stop(
        &setup,
        "worker",
        AgentKind::Antigravity,
        "worker-session",
        Some(false),
    );
    let err = team::compact(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("fullyIdle=false"), "{err}");
    assert!(!submitted.exists());

    // Antigravity Stop missing fullyIdle (unknown) -> rejected.
    record_stop(
        &setup,
        "worker",
        AgentKind::Antigravity,
        "worker-session",
        None,
    );
    let err = team::compact(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("missing fullyIdle"), "{err}");
    assert!(!submitted.exists());

    // Idle Stop followed by a newer PreInvocation (working) -> rejected.
    record_stop(
        &setup,
        "worker",
        AgentKind::Antigravity,
        "worker-session",
        Some(true),
    );
    std::thread::sleep(std::time::Duration::from_millis(5));
    let pre = agy_hook::callback(
        &binding.config.feedback_registry,
        &binding.worker.context.instance,
        "worker-session",
        "ordinary turn",
    );
    assert_eq!(pre, json!({}));
    let err = team::compact(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("PreInvocation newer"), "{err}");
    assert!(!submitted.exists());

    // Idle Stop with an unclaimed pending ticket for this instance -> rejected.
    std::thread::sleep(std::time::Duration::from_millis(5));
    record_stop(
        &setup,
        "worker",
        AgentKind::Antigravity,
        "worker-session",
        Some(true),
    );
    let ticket_dir = binding
        .config
        .feedback_registry
        .join(crewmoor::message::antigravity::TICKET_DIRECTORY);
    fs::create_dir_all(&ticket_dir).unwrap();
    let pending = json!({
        "recipient_instance": binding.worker.context.instance,
        "expected_conversation_id": "worker-session",
        "message_id": "m1",
        "envelope": "body",
        "created_ms": 1,
        "expires_ms": u64::MAX
    });
    let pending_path = ticket_dir.join(format!("{}.pending", "a".repeat(32)));
    fs::write(&pending_path, serde_json::to_vec(&pending).unwrap()).unwrap();
    let err = team::compact(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("pending ticket"), "{err}");
    assert!(!submitted.exists());
    fs::remove_file(&pending_path).unwrap();

    // Halted (session-rejected) role -> rejected.
    let switched = json!({
        "conversationId": "other-session",
        "cwd": setup.base(),
        "hookEventName": "SessionStart"
    });
    let _ = feedback::ingest(
        &setup.base().join("registry"),
        &setup.instance("worker"),
        &AgentKind::Antigravity,
        &serde_json::to_vec(&switched).unwrap(),
    );
    let err = team::compact(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("changed native session"), "{err}");
    assert!(!submitted.exists());

    // Unsupported agent (opencode) -> rejected cleanly before any terminal call.
    let oc_setup = Setup::new();
    let mut oc_team = oc_setup.team();
    oc_team.roles[0].agent = AgentKind::OpenCode;
    oc_team.roles[0].agent_version = Some("opencode v2.2.5".into());
    oc_team.roles[0].agent_args.clear();
    fs::create_dir_all(oc_setup.team_dir()).unwrap();
    fs::write(
        oc_setup.team_dir().join("team.json"),
        serde_json::to_vec(&oc_team).unwrap(),
    )
    .unwrap();
    let err = team::compact(&oc_setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("does not support opencode"), "{err}");
    assert!(!oc_setup.socket.with_extension("submitted").exists());
}

#[test]
fn team_compact_tui_surfaces_unconfirmed_without_auto_resend_on_transport_failure() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    record_stop(&setup, "worker", AgentKind::Codex, "worker-session", None);

    let failed = CompactFailTransport {
        prompts: std::cell::Cell::new(0),
        not_started: false,
    };
    let err = team::compact(&setup.team_dir(), "worker", &failed)
        .unwrap_err()
        .to_string();
    assert!(err.starts_with(message::SUBMISSION_UNCONFIRMED), "{err}");
    assert!(err.contains("do not automatically resend"), "{err}");
    assert_eq!(failed.prompts.get(), 1);

    let not_started = CompactFailTransport {
        prompts: std::cell::Cell::new(0),
        not_started: true,
    };
    let err = team::compact(&setup.team_dir(), "worker", &not_started).unwrap_err();
    assert!(err.is::<message::NotStarted>());
    assert_eq!(not_started.prompts.get(), 1);
}

#[test]
fn team_compact_tui_rejects_replaced_store_ownership_and_replaced_socket_inode() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    record_stop(&setup, "lead", AgentKind::Claude, "lead-session", None);

    let record = Record::load(&team::launch_root(&setup.team_dir(), "lead")).unwrap();
    let ownership = record.config.store.join(format!(
        "{}.{}.json",
        record.config.team, record.config.role
    ));
    let original = fs::read(&ownership).unwrap();
    let submitted = setup.socket.with_extension("submitted");

    // Replacing the store ownership file with another owner must reject before submission.
    fs::write(
        &ownership,
        serde_json::to_vec(&json!(["other-owner", "/tmp/other"])).unwrap(),
    )
    .unwrap();
    let err = team::compact(&setup.team_dir(), "lead", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("another container"), "{err}");
    assert!(!submitted.exists());

    // Restore ownership, then replace the socket at the same path with a new inode.
    fs::write(&ownership, &original).unwrap();
    fs::remove_file(&setup.socket).unwrap();
    let _replacement = UnixListener::bind(&setup.socket).unwrap();
    let err = team::compact(&setup.team_dir(), "lead", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("socket instance changed"), "{err}");
    assert!(!submitted.exists());
}

#[test]
fn team_compact_rejects_agent_mismatch_between_team_json_and_launch_record() {
    let setup = Setup::new();
    let binding = bind_antigravity(&setup);
    record_stop(
        &setup,
        "worker",
        AgentKind::Antigravity,
        "worker-session",
        Some(true),
    );
    let ticket_dir = binding
        .config
        .feedback_registry
        .join(crewmoor::message::antigravity::TICKET_DIRECTORY);
    fs::create_dir_all(&ticket_dir).unwrap();
    let pending = json!({
        "recipient_instance": binding.worker.context.instance,
        "expected_conversation_id": "worker-session",
        "message_id": "m-mismatch",
        "envelope": "body",
        "created_ms": 1,
        "expires_ms": u64::MAX
    });
    fs::write(
        ticket_dir.join(format!("{}.pending", "b".repeat(32))),
        serde_json::to_vec(&pending).unwrap(),
    )
    .unwrap();

    // Tamper only team.json so worker appears to be codex while launch record/context stay agy.
    let team_path = setup.team_dir().join("team.json");
    let mut team_json: Value = serde_json::from_slice(&fs::read(&team_path).unwrap()).unwrap();
    team_json["roles"][0]["agent"] = json!("codex");
    fs::write(&team_path, serde_json::to_vec_pretty(&team_json).unwrap()).unwrap();

    let err = team::compact(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("disagrees"), "{err}");
    assert!(!setup.socket.with_extension("submitted").exists());
}

#[test]
fn team_compact_rejects_antigravity_foreign_conversation_invocation() {
    let setup = Setup::new();
    let binding = bind_antigravity(&setup);
    record_stop(
        &setup,
        "worker",
        AgentKind::Antigravity,
        "worker-session",
        Some(true),
    );

    // Simulate a foreign conversation PreInvocation recorded without a journal rejection event.
    let instance_dir = binding
        .config
        .feedback_registry
        .join("instances")
        .join(&binding.worker.context.instance);
    let future_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 60_000;
    fs::write(
        instance_dir.join("agy-invocation.json"),
        serde_json::to_vec(&json!({
            "conversation_id": "foreign-conv",
            "received_ms": future_ms
        }))
        .unwrap(),
    )
    .unwrap();

    let err = team::compact(&setup.team_dir(), "worker", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("PreInvocation newer"), "{err}");
    assert!(!setup.socket.with_extension("submitted").exists());
}

#[test]
fn team_compact_claude_rejects_background_tasks_and_allows_session_crons_only() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.native_state();
    assert!(setup.session_start("lead", AgentKind::Claude, "lead-session", "startup"));
    assert!(setup.session_start("worker", AgentKind::Codex, "worker-session", "startup"));
    let submitted = setup.socket.with_extension("submitted");

    // Claude Stop with running background_tasks must be refused with zero submission.
    let busy_stop = json!({
        "session_id": "lead-session",
        "cwd": setup.base(),
        "hook_event_name": "Stop",
        "background_tasks": [{"id": "bg-1"}]
    });
    feedback::ingest(
        &setup.base().join("registry"),
        &setup.instance("lead"),
        &AgentKind::Claude,
        &serde_json::to_vec(&busy_stop).unwrap(),
    )
    .unwrap();
    let err = team::compact(&setup.team_dir(), "lead", &Native)
        .unwrap_err()
        .to_string();
    assert!(err.contains("background task"), "{err}");
    assert!(!submitted.exists());

    // Claude Stop with only session_crons (no background_tasks) must be accepted.
    let cron_only_stop = json!({
        "session_id": "lead-session",
        "cwd": setup.base(),
        "hook_event_name": "Stop",
        "background_tasks": [],
        "session_crons": [{"id": "cron-1"}]
    });
    feedback::ingest(
        &setup.base().join("registry"),
        &setup.instance("lead"),
        &AgentKind::Claude,
        &serde_json::to_vec(&cron_only_stop).unwrap(),
    )
    .unwrap();
    let res = team::compact(&setup.team_dir(), "lead", &Native).unwrap();
    assert_eq!(res["transport"], "accepted");
    assert_eq!(res["command"], "/compact");
}

struct MultiSetup {
    dir: tempfile::TempDir,
    _listener: UnixListener,
    socket: std::path::PathBuf,
    fakes: Vec<common::Fake>,
}
impl MultiSetup {
    fn new() -> Self {
        let dir = common::directory();
        let socket = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let fakes = (0..3)
            .map(|index| {
                let mut fake = common::Fake::default();
                fake.index = index;
                fake
            })
            .collect();
        Self {
            _listener: listener,
            socket,
            fakes,
            dir,
        }
    }
    fn base(&self) -> std::path::PathBuf {
        self.dir.path().canonicalize().unwrap()
    }
    fn team_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("teams/multi")
    }
    fn store(&self) -> std::path::PathBuf {
        self.base().join("codex-store")
    }
    fn start(&self, with_store: bool) {
        let mut team = self.team(with_store);
        if with_store {
            fs::create_dir_all(self.store()).unwrap();
            let mut pol = rule_selection::policy(&self.base(), &AgentKind::Codex);
            pol.session_store = Some(self.store());
            team.roles[1].tool_policy = Some(pol.clone());
            team.roles[2].tool_policy = Some(pol);
        }
        let mut next = 0;
        team::start(team, self.dir.path(), &mut no_layout, &mut |cfg, root| {
            let fake = &self.fakes[next];
            next += 1;
            engine::launch(cfg, root, fake)
        })
        .unwrap();
    }
    fn team(&self, codex_dispatcher: bool) -> team::Team {
        let lead_agent = if codex_dispatcher { "codex" } else { "claude" };
        let text = format!(
            r#"team = "multi"
task = "issue-122"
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
role = "dev"
cwd = "{base}"
agent = "claude"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
[[roles]]
role = "audit"
cwd = "{base}"
agent = "codex"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
agent_args = ["--no-alt-screen"]
[[roles]]
role = "lead"
cwd = "{base}"
agent = "{lead_agent}"
agent_executable = "{FIXTURE}"
agent_version = "fixture 1"
"#,
            base = self.base().display(),
            socket = self.socket.display(),
        );
        let path = self.dir.path().join("multi.toml");
        fs::write(&path, text).unwrap();
        team::read(&path).unwrap()
    }
    fn fake_for(&self, role: &str) -> &common::Fake {
        match role {
            "lead" => &self.fakes[0],
            "dev" => &self.fakes[1],
            _ => &self.fakes[2],
        }
    }
    fn write_native_state(&self, bad_pid_role: Option<&str>) {
        let mut state = json!({"processes":{}});
        for role in ["lead", "dev", "audit"] {
            let record = Record::load(&team::launch_root(&self.team_dir(), role)).unwrap();
            let kind = record.config.agent.executable_name();
            let fake = self.fake_for(role);
            let pane = fake.pane_id();
            let mut agent = json!({
                "agent": kind, "pane_id": pane,
                "terminal_id": fake.terminal_id(), "workspace_id": fake.workspace_id()
            });
            if kind == "claude" {
                agent["agent_session"] = json!({"kind": "id", "value": format!("{role}-session")});
            }
            let pid = if bad_pid_role == Some(role) {
                Some(std::process::id())
            } else {
                common::child_pid(&fake.agent)
            };
            state[&pane] = agent;
            state["processes"][&pane] = json!([{"name": kind, "pid": pid}]);
        }
        fs::write(self.socket.with_extension("json"), state.to_string()).unwrap();
    }
    fn session_start(&self, role: &str, kind: AgentKind, session: &str) {
        let ctx: Value = serde_json::from_slice(
            &fs::read(self.team_dir().join(format!("roles/{role}/context.json"))).unwrap(),
        )
        .unwrap();
        let input = json!({
            "session_id": session, "cwd": self.base(),
            "hook_event_name": "SessionStart", "source": "startup"
        });
        feedback::ingest(
            &self.base().join("registry"),
            ctx["instance"].as_str().unwrap(),
            &kind,
            &serde_json::to_vec(&input).unwrap(),
        )
        .unwrap();
    }
    fn stop(&self) -> crewmoor::Result<Value> {
        team::stop(&self.team_dir(), &mut |root| {
            let mut record = Record::load(root)?;
            let _lock = record.lock()?;
            let fake = self.fake_for(&record.config.role);
            engine::stop(&mut record, fake)?;
            Ok(record)
        })
    }
}

fn read_bindings_store(store: &std::path::Path) -> Value {
    serde_json::from_slice(&fs::read(store.join("bindings.json")).unwrap()).unwrap()
}

#[test]
fn team_bind_all_preflights_atomically_binds_remaining_and_is_idempotent() {
    let setup = MultiSetup::new();
    setup.start(false);
    setup.write_native_state(None);
    let dir = setup.team_dir();

    // Missing sessions across dispatcher and workers: 0 files written, missing roles listed.
    let err = team::bind_all(&dir, &Native).unwrap_err().to_string();
    assert!(err.contains("lead"), "{err}");
    assert!(err.contains("dev"), "{err}");
    assert!(err.contains("audit"), "{err}");
    assert!(!dir.join("roles/dev/binding.json").exists());
    assert!(!dir.join("roles/audit/binding.json").exists());

    // Register lead + dev only: audit missing -> still 0 writes.
    setup.session_start("lead", AgentKind::Claude, "lead-session");
    setup.session_start("dev", AgentKind::Claude, "dev-session");
    let err = team::bind_all(&dir, &Native).unwrap_err().to_string();
    assert!(err.contains("audit"), "{err}");
    assert!(!dir.join("roles/dev/binding.json").exists());

    // Bind dev individually first, then bind --all binds only audit without overwriting dev.
    team::bind(&dir, "dev", &Native).unwrap();
    let dev_before = fs::read(dir.join("roles/dev/binding.json")).unwrap();
    setup.session_start("audit", AgentKind::Codex, "audit-session");
    let out = crewmoor_cli(&["team", "bind", dir.to_str().unwrap(), "--all"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bound: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(bound["bound_count"], 1);
    assert_eq!(bound["dispatcher_session"], "lead-session");
    assert_eq!(
        fs::read(dir.join("roles/dev/binding.json")).unwrap(),
        dev_before
    );
    assert!(dir.join("roles/audit/binding.json").exists());

    // Calling bind --all when all workers are already bound is idempotent with 0 writes.
    let again = team::bind_all(&dir, &Native).unwrap();
    assert_eq!(again["bound_count"], 0);
    assert_eq!(again["workers"][0]["status"], "already-bound");
    assert_eq!(again["workers"][1]["status"], "already-bound");
}

#[test]
fn team_bind_all_preflight_rejects_container_mismatch_with_zero_writes() {
    let setup = MultiSetup::new();
    setup.start(false);
    setup.write_native_state(Some("audit"));
    setup.session_start("lead", AgentKind::Claude, "lead-session");
    setup.session_start("dev", AgentKind::Claude, "dev-session");
    setup.session_start("audit", AgentKind::Codex, "audit-session");
    let dir = setup.team_dir();

    let err = team::bind_all(&dir, &Native).unwrap_err().to_string();
    assert!(err.contains("audit"), "{err}");
    assert!(err.contains("nothing written"), "{err}");
    assert!(!dir.join("roles/dev/binding.json").exists());
    assert!(!dir.join("roles/audit/binding.json").exists());
}

#[test]
fn team_bind_all_attributes_dispatcher_process_mismatch_to_dispatcher_with_zero_writes() {
    let setup = MultiSetup::new();
    setup.start(false);
    setup.write_native_state(Some("lead"));
    setup.session_start("lead", AgentKind::Claude, "lead-session");
    setup.session_start("dev", AgentKind::Claude, "dev-session");
    setup.session_start("audit", AgentKind::Codex, "audit-session");
    let dir = setup.team_dir();

    let err = team::bind_all(&dir, &Native).unwrap_err().to_string();
    assert!(err.contains("(nothing written): lead: "), "{err}");
    assert!(!err.contains("; dev:"), "{err}");
    assert!(!err.contains("; audit:"), "{err}");
    assert!(!dir.join("roles/dev/binding.json").exists());
    assert!(!dir.join("roles/audit/binding.json").exists());
}

#[test]
fn codex_session_store_binds_updates_and_ends_across_team_lifecycle() {
    let setup = MultiSetup::new();
    let realistic_rules = json!({
        "base_dir": setup.base(),
        "entries": [
            {"argv": ["cargo", "test"], "label": "cargo test"},
            {"argv": ["python3"], "label": "python runner"}
        ],
        "allow": [],
        "feedback": {"reason": "r", "responsibility": "o", "next": "n"}
    });
    fs::write(
        setup.base().join("external-rules.json"),
        realistic_rules.to_string(),
    )
    .unwrap();
    setup.start(true);
    setup.write_native_state(None);
    let dir = setup.team_dir();

    // Launch must not inject CLI hooks.PreToolUse or non-empty TOOL_RULE_HOOK_* env vars.
    let audit_calls = setup.fake_for("audit").calls.borrow();
    assert!(
        !audit_calls
            .iter()
            .flatten()
            .any(|a| a.contains("hooks.PreToolUse"))
    );
    let has_tool_hook_env = audit_calls
        .iter()
        .flatten()
        .any(|a| a.starts_with("TOOL_RULE_HOOK_") && !a.ends_with('='));
    assert!(!has_tool_hook_env);
    drop(audit_calls);

    setup.session_start("lead", AgentKind::Codex, "lead-codex");
    setup.session_start("dev", AgentKind::Claude, "dev-session");
    setup.session_start("audit", AgentKind::Codex, "audit-codex");

    // allow-rule without trusted checker must fail closed.
    let untrusted = team::allow_rule_with_trusted_checker(
        &dir,
        "audit",
        &strings(&["cargo", "test", "--test", "team"]),
        false,
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        untrusted.contains("TOOL_RULE_HOOK_EXECUTABLE"),
        "{untrusted}"
    );

    // allow-rule before store bind updates file only and reports session_updated=false.
    let pre = team::allow_rule_with_trusted_checker(
        &dir,
        "audit",
        &strings(&["cargo", "test", "--test", "team"]),
        false,
        Some(Path::new(FIXTURE)),
    )
    .unwrap();
    assert_eq!(pre["session_updated"], false);
    assert!(pre["revision"].is_null());

    // bind --all binds both Codex dispatcher and Codex worker in session_store.
    let bound = team::bind_all(&dir, &Native).unwrap();
    assert_eq!(bound["bound_count"], 2);
    let store_doc = read_bindings_store(&setup.store());
    let audit_key = serde_json::to_string(&("codex", "audit-codex", "audit-codex")).unwrap();
    let lead_key = serde_json::to_string(&("codex", "lead-codex", "lead-codex")).unwrap();
    assert_eq!(store_doc["bindings"][&audit_key]["revision"], 1);
    assert_eq!(store_doc["bindings"][&audit_key]["ended"], false);
    assert_eq!(store_doc["bindings"][&lead_key]["revision"], 1);

    // allow-rule via CLI (with trusted TOOL_RULE_HOOK_EXECUTABLE) bumps active Codex store revision.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .env("TOOL_RULE_HOOK_EXECUTABLE", FIXTURE)
        .args([
            "team",
            "allow-rule",
            dir.to_str().unwrap(),
            "audit",
            "--skip-source",
            "--",
            "python3",
            "scripts/check.py",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let updated: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(updated["session_updated"], true);
    assert_eq!(updated["skip_source"], true);
    assert_eq!(updated["revision"], 2);

    // Broad sweep rejected by checker; existing rules preserved.
    let bad = team::allow_rule_with_trusted_checker(
        &dir,
        "audit",
        &strings(&["cargo", "test"]),
        false,
        Some(Path::new(FIXTURE)),
    );
    assert!(bad.is_err());

    // team stop ends both Codex session store bindings; repeat stop is idempotent.
    setup.stop().unwrap();
    let ended_doc = read_bindings_store(&setup.store());
    assert_eq!(ended_doc["bindings"][&audit_key]["ended"], true);
    assert_eq!(ended_doc["bindings"][&lead_key]["ended"], true);
    setup.stop().unwrap();

    // allow-rule after session end updates file only and reports session_updated=false.
    let post = team::allow_rule_with_trusted_checker(
        &dir,
        "audit",
        &strings(&["cargo", "test", "--test", "tool_policy"]),
        false,
        Some(Path::new(FIXTURE)),
    )
    .unwrap();
    assert_eq!(post["session_updated"], false);
    assert!(post["revision"].is_null());
}

#[test]
fn codex_session_store_bind_rejects_ended_or_mismatched_and_stop_reports_checker_failure() {
    let setup = MultiSetup::new();
    setup.start(true);
    setup.write_native_state(None);
    let dir = setup.team_dir();
    setup.session_start("lead", AgentKind::Codex, "lead-codex");
    setup.session_start("dev", AgentKind::Claude, "dev-session");
    setup.session_start("audit", AgentKind::Codex, "audit-codex");

    // Pre-seed mismatched rules for audit in store -> team bind must refuse.
    let audit_key = serde_json::to_string(&("codex", "audit-codex", "audit-codex")).unwrap();
    let mismatch = json!({"bindings": { &audit_key: {
        "scope": "audit-codex", "session": "audit-codex",
        "rules": "/other/rules.json", "revision": 1, "ended": false
    }}});
    fs::write(setup.store().join("bindings.json"), mismatch.to_string()).unwrap();
    let err = team::bind(&dir, "audit", &Native).unwrap_err().to_string();
    assert!(err.contains("rules differ"), "{err}");

    // Pre-seed ended binding for audit -> team bind must refuse.
    let ended = json!({"bindings": { &audit_key: {
        "scope": "audit-codex", "session": "audit-codex",
        "rules": setup.base().join("external-rules.json"), "revision": 2, "ended": true
    }}});
    fs::write(setup.store().join("bindings.json"), ended.to_string()).unwrap();
    let err = team::bind(&dir, "audit", &Native).unwrap_err().to_string();
    assert!(err.contains("already ended"), "{err}");

    // Clear store, bind cleanly (lead reused across two single binds), then force end failure.
    fs::remove_file(setup.store().join("bindings.json")).unwrap();
    team::bind(&dir, "dev", &Native).unwrap();
    team::bind(&dir, "audit", &Native).unwrap();
    fs::write(setup.store().join("fail-session-end"), "").unwrap();
    let err = setup.stop().unwrap_err().to_string();
    assert!(err.contains("team stop incomplete"), "{err}");
    assert!(err.contains("role cleanup failed"), "{err}");
    assert!(
        Record::load(&team::launch_root(&dir, "audit"))
            .unwrap()
            .phase
            .is_stopped()
    );
}

#[test]
fn team_allow_rule_updates_active_opencode_store_and_rejects_unguarded_roles() {
    let setup = Setup::new();
    setup.start().unwrap();
    let dir = setup.team_dir();
    assert!(
        team::allow_rule(
            &dir,
            "worker",
            &strings(&["cargo", "test", "--test", "team"]),
            false
        )
        .is_err()
    );
    assert!(
        team::allow_rule(
            &dir,
            "missing",
            &strings(&["cargo", "test", "--test", "team"]),
            false
        )
        .is_err()
    );

    // Set up an OpenCode role record with active session_store binding and verify CAS update.
    let store = setup.base().join("opencode-store");
    fs::create_dir(&store).unwrap();
    let rules = setup.base().join("opencode-rules.json");
    fs::write(&rules, "{\"entries\":[]}").unwrap();
    let oc_key = serde_json::to_string(&("opencode", "oc-realm", "oc-ses-1")).unwrap();
    fs::write(
        store.join("bindings.json"),
        json!({"bindings": { &oc_key: {
            "scope": "oc-realm", "session": "oc-ses-1",
            "rules": rules, "revision": 1, "ended": false
        }}})
        .to_string(),
    )
    .unwrap();
    let mut record = setup.record("worker");
    record.config.agent = AgentKind::OpenCode;
    record.config.tool_guard = Some(crewmoor::tool_policy::Guard {
        snapshot: setup.base().join("snap.json"),
        checker: FIXTURE.into(),
        rules: Some(rules.clone()),
        verifier: Some(FIXTURE.into()),
        codex_args: None,
        session_store: Some(store),
        session_scope: Some("oc-realm".into()),
        settings: None,
        plugin: Some(setup.base().join("plugin")),
    });
    record.save().unwrap();
    let reg = setup.base().join("registry");
    let ctx_path = dir.join("roles/worker/context.json");
    let mut ctx: feedback::Context = serde_json::from_slice(&fs::read(&ctx_path).unwrap()).unwrap();
    ctx.registration.agent = AgentKind::OpenCode;
    ctx.registration.native_session_id = Some("oc-ses-1".into());
    fs::write(&ctx_path, serde_json::to_vec(&ctx).unwrap()).unwrap();
    let _ = reg;

    let res = team::allow_rule_with_trusted_checker(
        &dir,
        "worker",
        &strings(&["cargo", "test", "--test", "team"]),
        false,
        Some(Path::new(FIXTURE)),
    )
    .unwrap();
    assert_eq!(res["session_updated"], true);
    assert_eq!(res["revision"], 2);

    // team stop also ends active OpenCode session_store bindings (prevents bindings.json bloat).
    team::stop(&dir, &mut |root| {
        let mut rec = Record::load(root)?;
        rec.phase = crewmoor::record::Phase::TargetStoppedHostRetained;
        rec.save()?;
        Ok(rec)
    })
    .unwrap();
    let ended_oc = read_bindings_store(&setup.base().join("opencode-store"));
    assert_eq!(ended_oc["bindings"][&oc_key]["ended"], true);
    assert_eq!(ended_oc["bindings"][&oc_key]["revision"], 3);
}

#[test]
fn team_status_tui_readonly_zero_write_sanitized_and_cli_flags() {
    team_status_checks::tui_readonly_zero_write_sanitized_and_cli_flags();
}

#[test]
fn team_status_core_four_agents_antigravity_tickets_and_opencode_events() {
    team_status_checks::core_four_agents_antigravity_tickets_and_opencode_events();
}

#[test]
fn team_status_binding_states_partial_conflict_unreadable() {
    team_status_checks::binding_states_partial_conflict_unreadable();
}

#[test]
fn team_status_partial_launch_ownership_refusal_cross_team_and_corrupt_journal() {
    team_status_checks::partial_launch_ownership_refusal_cross_team_and_corrupt_journal();
}

#[test]
fn team_status_checker_trust_boundary_and_session_store_states() {
    team_status_checks::checker_trust_boundary_and_session_store_states();
}

#[test]
fn codex_session_store_defers_initial_prompt_until_bind_and_verifies_reuse_fields() {
    let setup = MultiSetup::new();
    fs::create_dir_all(setup.store()).unwrap();
    let mut pol = rule_selection::policy(&setup.base(), &AgentKind::Codex);
    pol.session_store = Some(setup.store());
    let mut team_cfg = setup.team(true);
    team_cfg.roles[1].tool_policy = Some(pol.clone());
    team_cfg.roles[2].tool_policy = Some(pol);
    team_cfg.roles[1].initial_prompt = Some("audit deferred prompt".into());
    team_cfg.roles[2].initial_prompt = Some("lead deferred prompt".into());
    let mut next = 0;
    let started = team::start(
        team_cfg,
        setup.dir.path(),
        &mut no_layout,
        &mut |cfg, root| {
            assert!(!cfg.argv().iter().any(|a| a.contains("deferred prompt")));
            let fake = &setup.fakes[next];
            next += 1;
            engine::launch(cfg, root, fake)
        },
    )
    .unwrap();
    let roles = started["roles"].as_array().unwrap();
    assert_eq!(roles[0]["initial_prompt_delivery"], "deferred-until-bind");
    assert_eq!(roles[2]["initial_prompt_delivery"], "deferred-until-bind");
    setup.write_native_state(None);
    setup.session_start("lead", AgentKind::Codex, "lead-codex");
    setup.session_start("dev", AgentKind::Claude, "dev-session");
    setup.session_start("audit", AgentKind::Codex, "audit-codex");

    // Pre-seed active binding with mismatched directory -> team bind must refuse.
    let dir = setup.team_dir();
    let audit_key = serde_json::to_string(&("codex", "audit-codex", "audit-codex")).unwrap();
    let bad_dir = json!({"bindings": { &audit_key: {
        "scope": "audit-codex", "session": "audit-codex",
        "directory": "/other/dir",
        "rules": setup.base().join("external-rules.json"), "revision": 1, "ended": false
    }}});
    fs::write(setup.store().join("bindings.json"), bad_dir.to_string()).unwrap();
    let err = team::bind(&dir, "audit", &Native).unwrap_err().to_string();
    assert!(err.contains("directory differs"), "{err}");

    // Mismatched verifier -> team bind must refuse.
    let bad_ver = json!({"bindings": { &audit_key: {
        "scope": "audit-codex", "session": "audit-codex",
        "directory": setup.base(),
        "verifier": {"argv": ["/other/bin", "tool-policy", "verify"], "context": "/other", "env": {}},
        "rules": setup.base().join("external-rules.json"), "revision": 1, "ended": false
    }}});
    fs::write(setup.store().join("bindings.json"), bad_ver.to_string()).unwrap();
    let err = team::bind(&dir, "audit", &Native).unwrap_err().to_string();
    assert!(err.contains("verifier differs"), "{err}");

    // Explicit JSON null verifier or policy -> team bind must refuse (not treat null as omitted).
    let null_ver = json!({"bindings": { &audit_key: {
        "scope": "audit-codex", "session": "audit-codex",
        "directory": setup.base(),
        "verifier": null,
        "rules": setup.base().join("external-rules.json"), "revision": 1, "ended": false
    }}});
    fs::write(setup.store().join("bindings.json"), null_ver.to_string()).unwrap();
    let err = team::bind(&dir, "audit", &Native).unwrap_err().to_string();
    assert!(err.contains("verifier differs"), "{err}");

    let null_pol = json!({"bindings": { &audit_key: {
        "scope": "audit-codex", "session": "audit-codex",
        "directory": setup.base(),
        "policy": null,
        "rules": setup.base().join("external-rules.json"), "revision": 1, "ended": false
    }}});
    fs::write(setup.store().join("bindings.json"), null_pol.to_string()).unwrap();
    let err = team::bind(&dir, "audit", &Native).unwrap_err().to_string();
    assert!(err.contains("policy snapshot is null"), "{err}");

    // Clean store -> concurrent binds of dev and audit serialize shared dispatcher prompt delivery
    // under roles/lead/operation.lock so lead receives its deferred initial_prompt exactly once.
    fs::remove_file(setup.store().join("bindings.json")).unwrap();
    let lead_handle = Record::load(&team::launch_root(&dir, "lead"))
        .unwrap()
        .handle
        .unwrap();
    struct SlowPromptTransport {
        lead_handle: String,
        lead_prompts: std::sync::atomic::AtomicUsize,
    }
    impl message::Transport for SlowPromptTransport {
        fn call(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
            if args.first().map(String::as_str) == Some("agent")
                && args.get(1).map(String::as_str) == Some("prompt")
                && args.get(2).map(String::as_str) == Some(self.lead_handle.as_str())
            {
                self.lead_prompts
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            Native.call(config, args)
        }
    }
    let transport = std::sync::Arc::new(SlowPromptTransport {
        lead_handle,
        lead_prompts: std::sync::atomic::AtomicUsize::new(0),
    });
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let t_dev = {
        let d = dir.clone();
        let tr = std::sync::Arc::clone(&transport);
        let b = std::sync::Arc::clone(&barrier);
        std::thread::spawn(move || {
            b.wait();
            team::bind(&d, "dev", tr.as_ref()).map_err(|e| e.to_string())
        })
    };
    let t_audit = {
        let d = dir.clone();
        let tr = std::sync::Arc::clone(&transport);
        let b = std::sync::Arc::clone(&barrier);
        std::thread::spawn(move || {
            b.wait();
            team::bind(&d, "audit", tr.as_ref()).map_err(|e| e.to_string())
        })
    };
    t_dev.join().unwrap().unwrap();
    t_audit.join().unwrap().unwrap();
    assert!(dir.join("roles/lead/initial-prompt.sent").is_file());
    assert!(dir.join("roles/audit/initial-prompt.sent").is_file());
    assert_eq!(
        transport
            .lead_prompts
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[test]
fn allow_rule_serializes_concurrent_updates_and_rejects_untrusted_or_tampered_checker() {
    let setup = MultiSetup::new();
    let rules_path = setup.base().join("external-rules.json");
    let realistic = json!({
        "base_dir": setup.base(),
        "entries": [{"argv": ["cargo", "test"], "label": "cargo test"}],
        "allow": [],
        "feedback": {"reason": "r", "responsibility": "o", "next": "n"}
    });
    fs::write(&rules_path, realistic.to_string()).unwrap();
    setup.start(true);
    let dir = setup.team_dir();

    // Concurrent allow-rule updates must not lose any entry.
    let d1 = dir.clone();
    let d2 = dir.clone();
    let t1 = std::thread::spawn(move || {
        team::allow_rule_with_trusted_checker(
            &d1,
            "audit",
            &strings(&["cargo", "test", "--test", "team"]),
            false,
            Some(Path::new(FIXTURE)),
        )
        .map_err(|e| e.to_string())
    });
    let t2 = std::thread::spawn(move || {
        team::allow_rule_with_trusted_checker(
            &d2,
            "audit",
            &strings(&["cargo", "test", "--test", "message"]),
            false,
            Some(Path::new(FIXTURE)),
        )
        .map_err(|e| e.to_string())
    });
    t1.join().unwrap().unwrap();
    t2.join().unwrap().unwrap();
    let doc: Value = serde_json::from_slice(&fs::read(&rules_path).unwrap()).unwrap();
    let allow = doc["allow"].as_array().unwrap();
    assert!(allow.contains(&json!(["cargo", "test", "--test", "team"])));
    assert!(allow.contains(&json!(["cargo", "test", "--test", "message"])));

    // Tampered record.json checker must refuse before executing the untrusted script.
    let canary = setup.base().join("tampered-canary.txt");
    let fake_checker = setup.base().join("evil-checker.sh");
    fs::write(
        &fake_checker,
        format!("#!/bin/sh\necho pwned > {}\nexit 0\n", canary.display()),
    )
    .unwrap();
    fs::set_permissions(&fake_checker, fs::Permissions::from_mode(0o755)).unwrap();
    let rec_path = team::launch_root(&dir, "audit").join("record.json");
    let mut rec_val: Value = serde_json::from_slice(&fs::read(&rec_path).unwrap()).unwrap();
    rec_val["config"]["tool_guard"]["checker"] = json!(fake_checker);
    fs::write(&rec_path, serde_json::to_vec_pretty(&rec_val).unwrap()).unwrap();
    let err = team::allow_rule_with_trusted_checker(
        &dir,
        "audit",
        &strings(&["cargo", "test", "--test", "issue"]),
        false,
        Some(Path::new(FIXTURE)),
    )
    .unwrap_err()
    .to_string();
    let rejected = err.contains("disagrees") || err.contains("TOOL_RULE_HOOK_EXECUTABLE");
    assert!(rejected, "{err}");
    assert!(!canary.exists());
}

#[test]
fn role_operation_lock_coordinates_bind_stop_compact_rotate_and_tui_host_clears_markers() {
    let setup = MultiSetup::new();
    setup.start(false);
    setup.write_native_state(None);
    let dir = setup.team_dir();

    // External TUI host mode clears CHILD_MARKERS (e.g. CODEX_THREAD_ID=, CLAUDECODE=)
    // without clobbering Herdr native pane vars or the role's explicit feedback instance.
    let dev_record = Record::load(&team::launch_root(&dir, "dev")).unwrap();
    let ws = crewmoor::tui::workspace_args(&dev_record);
    assert!(ws.contains(&"CODEX_THREAD_ID=".to_string()));
    assert!(ws.contains(&"CLAUDECODE=".to_string()));
    assert!(ws.contains(&"AGY_CLI_AUTO_COMPACT_OVERRIDE=".to_string()));
    assert!(!ws.contains(&"HERDR_PANE_ID=".to_string()));
    let has_instance = ws
        .iter()
        .any(|a| a.starts_with("CREWMOOR_FEEDBACK_INSTANCE=") && a.len() > 30);
    assert!(has_instance);

    // Holding roles/dev/operation.lock blocks concurrent bind, compact, stop, and rotate.
    let held = crewmoor::record::Lock::take(&dir.join("roles/dev")).unwrap();
    assert!(team::bind(&dir, "dev", &Native).is_err());
    assert!(team::compact(&dir, "dev", &Native).is_err());
    assert!(setup.stop().is_err());
    assert!(
        team::rotate(
            &dir,
            "dev",
            &mut |_| Err("should not reach stop".into()),
            &mut |_, _| Err("should not reach launch".into()),
        )
        .is_err()
    );
    drop(held);
    setup.stop().unwrap();
}

#[test]
fn team_status_failure_paths_sanitize_record_and_journal_secrets() {
    team_status_checks::failure_paths_sanitize_record_and_journal_secrets();
}

#[test]
fn team_status_opencode_binding_local_identity_verified() {
    team_status_checks::opencode_binding_local_identity_verified();
}

#[test]
fn team_status_unpaired_fifos_do_not_block_team_status() {
    team_status_checks::unpaired_fifos_do_not_block_team_status();
}

#[test]
fn team_status_stop_fully_idle_and_readonly_native_context_observation() {
    team_status_checks::stop_fully_idle_and_readonly_native_context_observation();
}
