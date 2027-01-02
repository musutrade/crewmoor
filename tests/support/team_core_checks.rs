//! #16 synthetic core team: start/bind/stop against an existing App core target.
use super::common;
use crewmoor::{
    config::AgentKind,
    engine,
    feedback::{self, INSTANCE_ENV},
    message::{self, Binding, Message, Transport},
    native::Runner,
    process,
    record::Record,
    team,
};
use serde_json::{Value, json};
use std::{cell::RefCell, fs, io::Read, os::unix::net::UnixListener, path::PathBuf};

const FIXTURE: &str = env!("CARGO_BIN_EXE_transport-fixture");

/// The existing App core: one socket, one clean server process per role fake.
struct Host<'a>(&'a common::Fake);
impl Runner for Host<'_> {
    fn call(&self, r: &Record, args: &[String]) -> crewmoor::Result<Value> {
        if r.config.agent == AgentKind::OpenCode && args.first().is_some_and(|arg| arg == "run") {
            let (method, params) = crewmoor::app::request(r, args)?;
            assert_eq!(method, "terminal.run");
            assert_eq!(params["argv"], json!(crewmoor::core::launch_argv(r)));
        }
        self.0.call(r, args)
    }
    fn boot(&self, _r: &Record) -> crewmoor::Result<process::Identity> {
        process::identity(common::child_pid(&self.0.child).ok_or("missing host")?)
    }
}
struct Setup {
    dir: tempfile::TempDir,
    _listener: UnixListener,
    socket: PathBuf,
    fakes: Vec<common::Fake>,
    layout_reads: std::cell::Cell<usize>,
}
fn clean_host() -> std::process::Child {
    let mut command = std::process::Command::new(FIXTURE);
    for marker in crewmoor::app::CHILD_MARKERS {
        command.env_remove(marker);
    }
    let mut child = command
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
impl Setup {
    fn new() -> Self {
        let dir = common::directory();
        let socket = dir.path().join("existing.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let fakes = (0..2)
            .map(|index| {
                let mut fake = common::Fake::default();
                fake.index = index;
                *fake.child.borrow_mut() = Some(clean_host());
                fake
            })
            .collect();
        let target = format!(
            "session = \"app-stable\"\nsocket = \"{}\"\ncore_id = \"own-core\"\n\
             machine = \"user-machine\"\nspace_id = \"user-machine/sp-existing\"\n\
             tab_id = \"tb-existing\"\n",
            socket.display()
        );
        fs::write(dir.path().join("app-target.toml"), target).unwrap();
        Self {
            _listener: listener,
            socket,
            fakes,
            dir,
            layout_reads: std::cell::Cell::new(0),
        }
    }
    fn base(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }
    fn team(&self) -> team::Team {
        let text = format!(
            r#"team = "core"
task = "issue-16"
runtime = "core"
runtime_binary = "/no-cli-spawn-allowed"
runtime_version = "hc 0.1.15"
app_target = "{base}/app-target.toml"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "lead"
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
        );
        let path = self.dir.path().join("team.toml");
        fs::write(&path, text).unwrap();
        team::read(&path).unwrap()
    }
    /// A realistic state path: longer than the 45-byte private socket limit.
    fn state(&self) -> PathBuf {
        self.base()
            .join("a-state-root-longer-than-private-sockets-allow")
    }
    fn team_dir(&self) -> PathBuf {
        self.state().join("teams/core")
    }
    fn start(&self) -> crewmoor::Result<Value> {
        self.start_team(self.team())
    }
    fn start_team(&self, team: team::Team) -> crewmoor::Result<Value> {
        let mut next = 0;
        team::start(team, &self.state(), &mut layout(self), &mut |cfg, root| {
            let fake = &self.fakes[next];
            next += 1;
            let mut cfg = cfg;
            cfg.resolve_target()?;
            let mut record = Record::prepare(cfg, root)?;
            crewmoor::opencode::prepare::prepare(&record)?;
            if record.config.agent == AgentKind::OpenCode {
                let alias = crewmoor::opencode::prepare::alias(&record);
                // Synthetic host uses the transport process, not a native OpenCode TUI.
                fs::remove_file(&alias)?;
                std::os::unix::fs::symlink(FIXTURE, alias)?;
            }
            engine::start_prepared(&mut record, &Host(fake))?;
            Ok(record)
        })
    }
    /// Roles start dispatcher first: lead uses fake 0, worker fake 1.
    fn fake(&self, role: &str) -> &common::Fake {
        &self.fakes[usize::from(role == "worker")]
    }
    fn stop(&self) -> crewmoor::Result<Value> {
        team::stop(&self.team_dir(), &mut |root| {
            let mut record = Record::load(root)?;
            let _lock = record.lock()?;
            let fake = self.fake(&record.config.role);
            engine::stop(&mut record, &Host(fake))?;
            Ok(record)
        })
    }
    fn record(&self, role: &str) -> Record {
        Record::load(&team::launch_root(&self.team_dir(), role)).unwrap()
    }
    fn instance(&self, role: &str) -> String {
        self.record(role).config.feedback_instance.unwrap()
    }
    fn session_start(&self, role: &str, kind: AgentKind, session: &str) {
        let input = json!({"session_id":session,"cwd":self.base(),
            "hook_event_name":"SessionStart","source":"startup"});
        feedback::ingest(
            &self.base().join("registry"),
            &self.instance(role),
            &kind,
            &serde_json::to_vec(&input).unwrap(),
        )
        .unwrap();
    }
}
/// The existing App layout as the dispatcher's fake core serves it (`doc.get`).
fn layout(setup: &Setup) -> impl FnMut(&crewmoor::app::Binding) -> crewmoor::Result<Value> + '_ {
    |app| {
        assert_eq!(app.socket, setup.socket);
        let fake = &setup.fakes[0];
        setup.layout_reads.set(setup.layout_reads.get() + 1);
        Ok(fake.app_doc.borrow().clone().unwrap_or_else(|| {
            json!({"version":1,"value":{"spaces":[{"id":"sp-existing","tabs":[{"id":"tb-existing"}]}]}})
        }))
    }
}
/// Message side of the same existing core: status, terminal get and send only.
struct Core<'a> {
    setup: &'a Setup,
    sends: RefCell<Vec<Vec<String>>>,
}
impl Transport for Core<'_> {
    fn call(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        let socket = self.setup.socket.canonicalize()?;
        assert_eq!(config.socket, socket);
        match args.first().map(String::as_str) {
            Some("server") => Ok(json!({"core":{"id":"own-core"},"version":"0.1.15"})),
            Some("get") => self.terminal(&args[1]),
            Some("send") => {
                self.sends.borrow_mut().push(args.to_vec());
                Ok(json!({"turn":0}))
            }
            _ => Err("unexpected core message call".into()),
        }
    }
}
impl Core<'_> {
    fn new(setup: &Setup) -> Core<'_> {
        Core {
            setup,
            sends: RefCell::default(),
        }
    }
    fn terminal(&self, handle: &str) -> crewmoor::Result<Value> {
        for role in ["lead", "worker"] {
            let record = self.setup.record(role);
            if record.handle.as_deref() == Some(handle) {
                return Ok(self.setup.fake(role).terminal(&record));
            }
        }
        Err("terminal absent".into())
    }
}
fn report() -> Message {
    Message {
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
    }
}

#[test]
fn core_team_start_launches_each_role_in_the_existing_app_core_with_markers() {
    let setup = Setup::new();
    let started = setup.start().unwrap();
    let dir = setup.team_dir();
    assert_eq!(started["team_dir"], json!(dir));
    assert_eq!(started["roles"][0]["role"], "lead");
    assert_eq!(started["roles"][1]["role"], "worker");
    let snapshot: Value =
        serde_json::from_slice(&fs::read(dir.join("team.json")).unwrap()).unwrap();
    assert_eq!(snapshot["runtime"], "core");
    for role in ["lead", "worker"] {
        let record = setup.record(role);
        let fake = setup.fake(role);
        assert!(!record.server_owned);
        assert_eq!(record.binding_scope, "terminal");
        assert_eq!(record.session, "app-stable");
        assert_eq!(record.handle, Some(fake.address()));
        assert!(record.process_verified);
        assert!(record.config.core_app().is_some());
        assert!(record.config.tui_host().is_none());
        record.binding().unwrap();
        assert!(dir.join(format!("roles/{role}/core.json")).exists());
        let calls = fake.calls.borrow();
        let run = calls.iter().find(|c| c[0] == "run").unwrap();
        let (method, params) = crewmoor::app::request(&record, run).unwrap();
        assert_eq!(method, "terminal.run");
        assert_eq!(params["env"], json!({INSTANCE_ENV: setup.instance(role)}));
        let prompt = record.config.initial_prompt.as_ref().unwrap();
        assert_eq!(
            params["argv"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|arg| arg.as_str() == Some(prompt))
                .count(),
            1
        );
        assert!(!calls.iter().any(|c| c[..] == ["server", "start"]));
    }
    let worker = setup.record("worker");
    assert_eq!(
        worker.config.argv().last().unwrap(),
        "Read the task file and report once."
    );
    assert!(worker.config.argv().contains(&"--no-daemon".to_owned()));
    let again = setup.start().unwrap_err().to_string();
    assert!(again.contains("team directory exists"));
    for fake in &setup.fakes {
        assert_eq!(
            fake.calls
                .borrow()
                .iter()
                .filter(|call| call[0] == "run")
                .count(),
            1
        );
    }
}

#[test]
fn opencode_core_team_app_target_retains_the_private_launch_argv_and_identity() {
    let setup = Setup::new();
    let mut team = setup.team();
    for role in &mut team.roles {
        role.agent = AgentKind::OpenCode;
        role.agent_version = Some("opencode v2.2.5".into());
        role.agent_args.clear();
        role.initial_prompt = Some("single native bootstrap".into());
    }
    setup.start_team(team).unwrap();
    for role in ["lead", "worker"] {
        let record = setup.record(role);
        let args = crewmoor::core::launch_args(&record).unwrap();
        let (_, params) = crewmoor::app::request(&record, &args).unwrap();
        let argv: Vec<String> = serde_json::from_value(params["argv"].clone()).unwrap();
        let alias = crewmoor::opencode::prepare::alias(&record);
        assert!(argv.contains(&alias.display().to_string()));
        let launch_env = format!(
            "{}={}",
            crewmoor::opencode::prepare::LAUNCH_ENV,
            crewmoor::opencode::prepare::launch_file(&record).display()
        );
        assert!(argv.contains(&launch_env));
        assert_eq!(argv.iter().filter(|arg| *arg == "--prompt").count(), 1);
        assert_eq!(
            record.agent_process.as_ref().unwrap().executable,
            alias.canonicalize().unwrap()
        );
        assert!(record.process_verified);
        assert!(!record.server_owned);
        assert!(record.config.core_app_target().is_none());
        assert!(record.config.core_app().is_some());
    }
}
#[test]
fn core_team_bind_uses_the_app_target_identity_and_messages_through_core() {
    let setup = Setup::new();
    setup.start().unwrap();
    let dir = setup.team_dir();
    let core = Core::new(&setup);
    let early = team::bind(&dir, "worker", &core).unwrap_err().to_string();
    assert!(early.contains("not registered"));
    setup.session_start("lead", AgentKind::Claude, "lead-session");
    setup.session_start("worker", AgentKind::Codex, "worker-session");
    let bound = team::bind(&dir, "worker", &core).unwrap();
    assert_eq!(bound["dispatcher_session"], "lead-session");
    assert_eq!(bound["worker_session"], "worker-session");
    assert!(team::bind(&dir, "worker", &core).is_err());
    assert!(core.sends.borrow().is_empty());
    for fake in &setup.fakes {
        assert_eq!(
            fake.calls
                .borrow()
                .iter()
                .filter(|call| call[0] == "run")
                .count(),
            1
        );
    }
    let binding: Binding =
        serde_json::from_slice(&fs::read(dir.join("roles/worker/binding.json")).unwrap()).unwrap();
    assert_eq!(binding.config.core_id(), Some("own-core"));
    assert_eq!(binding.config.core_version(), Some("0.1.15"));
    assert!(binding.worker.tui_terminal_id().is_none());
    assert!(binding.worker.tui_process().is_none());
    assert_eq!(binding.worker.core_identity().unwrap().created_ms, 42);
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
    let report = report();
    let receipt = message::send(&binding, &report, &core).unwrap();
    assert_eq!(receipt.transport, "accepted");
    assert_eq!(receipt.native_turn, Some(0));
    let sends = core.sends.borrow();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0][1], setup.fake("lead").address());
}

#[test]
fn core_team_bind_refuses_a_terminal_generation_this_team_did_not_launch() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.session_start("lead", AgentKind::Claude, "lead-session");
    setup.session_start("worker", AgentKind::Codex, "worker-session");
    let path = team::launch_root(&setup.team_dir(), "worker").join("record.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["created_ms"] = json!(41);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let error = team::bind(&setup.team_dir(), "worker", &Core::new(&setup))
        .unwrap_err()
        .to_string();
    assert!(error.contains("not the resource launched by this team"));
    assert!(!setup.team_dir().join("roles/worker/binding.json").exists());
}

#[test]
fn core_team_stop_removes_only_owned_terminals_and_keeps_the_app_core() {
    let setup = Setup::new();
    setup.start().unwrap();
    *setup.fakes[1].extra.borrow_mut() = true;
    let stopped = setup.stop().unwrap();
    for (index, role) in ["lead", "worker"].into_iter().enumerate() {
        assert_eq!(
            stopped["roles"][index]["result"],
            "target-stopped-host-retained"
        );
        let fake = setup.fake(role);
        assert!(*fake.removed.borrow());
        assert!(!*fake.stopped.borrow());
        let calls = fake.calls.borrow();
        assert!(!calls.iter().any(|c| c[..] == ["server", "stop"]));
        assert!(!calls.iter().any(|c| c[0] == "ls"));
        process::same(setup.record(role).server.as_ref().unwrap()).unwrap();
        assert!(setup.record(role).binding().is_err());
    }
    assert!(setup.socket.exists());
    let again = setup.stop().unwrap();
    assert_eq!(again["roles"][1]["result"], "target-stopped-host-retained");
}

#[test]
fn core_team_example_and_target_rules() {
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/team-core.toml");
    team::read(&example).unwrap().validate().unwrap();
    let setup = Setup::new();
    let mut team = setup.team();
    team.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore { app_target: None });
    assert!(team.validate().is_err());
    let mut team = setup.team();
    team.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
        host: Some(crewmoor::config::Host {
            socket: setup.socket.clone(),
            server_version: "0.9.4".into(),
            workspace_id: None,
        }),
        workspace_label: None,
    });
    assert!(team.validate().is_err());
    // An unreadable target fails explicit placement preflight before any write/core call.
    let mut team = setup.team();
    team.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
        app_target: Some(setup.dir.path().join("missing.toml")),
    });
    team.validate().unwrap();
    team::start(
        team,
        &setup.state(),
        &mut layout(&setup),
        &mut |cfg, root| engine::launch(cfg, root, &Host(&setup.fakes[0])),
    )
    .unwrap_err();
    assert!(!setup.team_dir().exists());
    assert!(setup.fakes[0].calls.borrow().is_empty());
}

/// Labels the App adoption reads from this role's `terminal.run` request.
fn tab_labels(setup: &Setup, role: &str) -> (Value, Value) {
    let record = setup.record(role);
    let calls = setup.fake(role).calls.borrow();
    let run = calls.iter().find(|c| c[0] == "run").unwrap();
    let (_, params) = crewmoor::app::request(&record, run).unwrap();
    let labels = &params["labels"];
    (labels["herdr.space"].clone(), labels["herdr.tab"].clone())
}
fn tab_doc() -> Value {
    json!({"version":1,"value":{"spaces":[{"id":"sp-existing",
        "tabs":[{"id":"tb-existing"},{"id":"tb-lead"},{"id":"tb-worker"}]}]}})
}
fn start_team(setup: &Setup, team: team::Team) -> crewmoor::Result<Value> {
    let mut next = 0;
    team::start(
        team,
        &setup.state(),
        &mut layout(setup),
        &mut |cfg, root| {
            let fake = &setup.fakes[next];
            next += 1;
            let mut cfg = cfg;
            cfg.resolve_target()?;
            let mut record = Record::prepare(cfg, root)?;
            crewmoor::opencode::prepare::prepare(&record)?;
            if record.config.agent == AgentKind::OpenCode {
                let alias = crewmoor::opencode::prepare::alias(&record);
                // Synthetic host uses the transport process, not a native OpenCode TUI.
                fs::remove_file(&alias)?;
                std::os::unix::fs::symlink(FIXTURE, alias)?;
            }
            engine::start_prepared(&mut record, &Host(fake))?;
            Ok(record)
        },
    )
}

#[test]
fn core_team_role_tab_id_overrides_the_target_tab_for_that_role_only() {
    let setup = Setup::new();
    for fake in &setup.fakes {
        *fake.app_doc.borrow_mut() = Some(tab_doc());
    }
    let mut team = setup.team();
    team.roles[0].host_placement = Some(crewmoor::host::spec::RoleHostPlacement::HerdrCore {
        tab_id: Some("tb-worker".into()),
    });
    team.roles[1].host_placement = Some(crewmoor::host::spec::RoleHostPlacement::HerdrCore {
        tab_id: Some("user-machine/tb-lead".into()),
    });
    start_team(&setup, team).unwrap();
    for (role, tab) in [("lead", "tb-lead"), ("worker", "tb-worker")] {
        assert_eq!(tab_labels(&setup, role), (json!("sp-existing"), json!(tab)));
        let record = setup.record(role);
        let app = record.config.core_app().unwrap();
        assert_eq!(app.space_id.as_deref(), Some("user-machine/sp-existing"));
        assert!(record.config.core_app_target().is_none());
    }
}

#[test]
fn core_team_without_role_tab_id_keeps_the_target_tab() {
    let setup = Setup::new();
    start_team(&setup, setup.team()).unwrap();
    for role in ["lead", "worker"] {
        let labels = tab_labels(&setup, role);
        assert_eq!(labels, (json!("sp-existing"), json!("tb-existing")));
    }
    let snapshot: Value =
        serde_json::from_slice(&fs::read(setup.team_dir().join("team.json")).unwrap()).unwrap();
    assert_eq!(snapshot["schema_version"], json!(2));
    assert_eq!(snapshot["roles"][0].get("host_placement"), None);
}

#[test]
fn core_team_new_target_tab_and_new_role_override_preserve_each_source() {
    let setup = Setup::new();
    let target = setup.dir.path().join("app-target.toml");
    let text = fs::read_to_string(&target)
        .unwrap()
        .replace("tb-existing", "tb-new-target");
    fs::write(target, text).unwrap();
    let mut team = setup.team();
    team.roles[0].host_placement = Some(crewmoor::host::spec::RoleHostPlacement::HerdrCore {
        tab_id: Some("tb-new-worker".into()),
    });
    start_team(&setup, team).unwrap();
    assert_eq!(tab_labels(&setup, "lead").1, json!("tb-new-target"));
    assert_eq!(tab_labels(&setup, "worker").1, json!("tb-new-worker"));
    assert!(setup.record("lead").core_project().is_none());
    assert!(setup.record("worker").core_project().is_none());
    setup.stop().unwrap();
}

#[test]
fn core_team_role_tab_id_rules_are_checked_before_any_write() {
    let setup = Setup::new();
    let mut team = setup.team();
    for bad in [
        "tb bad",
        "other-machine/tb-new",
        "user-machine/tb/extra",
        "",
    ] {
        team.roles[0].host_placement = Some(crewmoor::host::spec::RoleHostPlacement::HerdrCore {
            tab_id: Some(bad.into()),
        });
        assert!(start_team(&setup, team.clone()).is_err());
        assert!(!setup.team_dir().exists());
    }
    fs::write(
        setup.dir.path().join("project-target.toml"),
        format!(
            "session = \"app-stable\"\nsocket = \"{}\"\ncore_id = \"own-core\"\n\
             machine = \"user-machine\"\n",
            setup.socket.display()
        ),
    )
    .unwrap();
    let mut team = setup.team();
    team.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
        app_target: Some(setup.dir.path().join("project-target.toml")),
    });
    team.roles[0].host_placement = Some(crewmoor::host::spec::RoleHostPlacement::HerdrCore {
        tab_id: Some("tb-worker".into()),
    });
    let error = start_team(&setup, team).unwrap_err().to_string();
    assert!(error.contains("needs space_id"));
    assert!(!setup.team_dir().exists());
    assert_eq!(setup.layout_reads.get(), 0);
}

#[test]
fn core_team_new_role_tabs_are_forwarded_without_precreation() {
    let setup = Setup::new();
    let mut team = setup.team();
    for role in &mut team.roles {
        role.host_placement = Some(crewmoor::host::spec::RoleHostPlacement::HerdrCore {
            tab_id: Some(format!("user-machine/tb-new-{}", role.role)),
        });
    }
    start_team(&setup, team).unwrap();
    assert_eq!(setup.layout_reads.get(), 1);
    for role in ["lead", "worker"] {
        assert!(setup.record(role).core_project().is_none());
        assert_eq!(
            tab_labels(&setup, role),
            (json!("sp-existing"), json!(format!("tb-new-{role}")))
        );
    }
    setup.stop().unwrap();
}

#[test]
fn core_team_new_target_tab_is_checked_by_space_even_without_role_overrides() {
    let setup = Setup::new();
    let path = setup.dir.path().join("app-target.toml");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("tb-existing", "user-machine/tb-new-target");
    fs::write(path, text).unwrap();
    start_team(&setup, setup.team()).unwrap();
    assert_eq!(setup.layout_reads.get(), 1);
    assert_eq!(tab_labels(&setup, "lead").1, json!("tb-new-target"));
    assert_eq!(tab_labels(&setup, "worker").1, json!("tb-new-target"));
    setup.stop().unwrap();
}

#[test]
fn core_team_missing_explicit_space_withholds_before_any_write_with_or_without_role_tabs() {
    let setup = Setup::new();
    *setup.fakes[0].app_doc.borrow_mut() = Some(json!({"version":1,"value":{"spaces":[
        {"id":"other-space","tabs":[]}]}}));
    for tab in [None, Some("tb-new".into())] {
        let mut team = setup.team();
        team.roles[0].host_placement =
            tab.map(|t| crewmoor::host::spec::RoleHostPlacement::HerdrCore { tab_id: Some(t) });
        let error = start_team(&setup, team).unwrap_err().to_string();
        assert!(error.contains("space does not exist"));
        assert!(!setup.team_dir().exists());
        assert!(setup.fakes.iter().all(|f| f.calls.borrow().is_empty()));
    }
}

#[test]
fn core_team_without_role_tab_id_checks_explicit_space_before_start() {
    let setup = Setup::new();
    start_team(&setup, setup.team()).unwrap();
    assert_eq!(setup.layout_reads.get(), 1);
}

#[test]
fn core_team_project_placement_without_role_tabs_skips_preflight_layout_read() {
    let setup = Setup::new();
    let target = setup.dir.path().join("app-target.toml");
    let mut app: crewmoor::app::Binding =
        toml::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
    app.space_id = None;
    app.tab_id = None;
    fs::write(target, toml::to_string(&app).unwrap()).unwrap();
    start_team(&setup, setup.team()).unwrap();
    assert_eq!(setup.layout_reads.get(), 0);
    assert!(setup.record("lead").core_project().is_some());
    assert!(setup.record("worker").core_project().is_some());
    setup.stop().unwrap();
}

struct CoreCompactProxy<'a> {
    inner: &'a Core<'a>,
    status_state: Option<&'static str>,
    fail_send: bool,
    reject_if_mismatch: bool,
    halt_on_get: Option<(usize, PathBuf, String, PathBuf)>,
    gets: std::cell::Cell<usize>,
    sends: std::cell::Cell<usize>,
    recorded_sends: RefCell<Vec<Vec<String>>>,
}
impl Transport for CoreCompactProxy<'_> {
    fn call(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        match args.first().map(String::as_str) {
            Some("get") => self.get_with_status(config, args),
            Some("send") => self.handle_send(config, args),
            _ => self.inner.call(config, args),
        }
    }
}
impl<'a> CoreCompactProxy<'a> {
    fn new(inner: &'a Core<'a>) -> Self {
        Self {
            inner,
            status_state: None,
            fail_send: false,
            reject_if_mismatch: false,
            halt_on_get: None,
            gets: std::cell::Cell::new(0),
            sends: std::cell::Cell::new(0),
            recorded_sends: RefCell::new(Vec::new()),
        }
    }
    fn get_with_status(
        &self,
        config: &message::Config,
        args: &[String],
    ) -> crewmoor::Result<Value> {
        let index = self.gets.get() + 1;
        self.gets.set(index);
        self.maybe_inject_halt(index);
        let mut value = self.inner.call(config, args)?;
        if let Some(state) = self.status_state {
            value["reported"] = json!(true);
            value["status"] = json!({"state": state});
        }
        Ok(value)
    }
    fn handle_send(&self, config: &message::Config, args: &[String]) -> crewmoor::Result<Value> {
        self.sends.set(self.sends.get() + 1);
        self.recorded_sends.borrow_mut().push(args.to_vec());
        if self.fail_send {
            return Err("synthetic core send lost".into());
        }
        if self.reject_if_mismatch {
            return Err(
                "native condition_not_met: terminal state is working, expected idle".into(),
            );
        }
        self.inner.call(config, args)
    }
    fn maybe_inject_halt(&self, index: usize) {
        let Some((target, registry, instance, cwd)) = &self.halt_on_get else {
            return;
        };
        if index != *target {
            return;
        }
        let switched = json!({
            "session_id": format!("switched-{index}"),
            "cwd": cwd,
            "hook_event_name": "SessionStart",
            "source": "clear"
        });
        let _ = feedback::ingest(
            registry,
            instance,
            &AgentKind::Codex,
            &serde_json::to_vec(&switched).unwrap(),
        );
    }
}

#[test]
fn core_team_compact_accepts_idle_role_and_rejects_busy_or_unconfirmed() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.session_start("lead", AgentKind::Claude, "lead-session");
    setup.session_start("worker", AgentKind::Codex, "worker-session");
    let core = Core::new(&setup);

    // State unknown before native Stop -> rejected without sending.
    let err = team::compact(&setup.team_dir(), "worker", &core)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not known to be idle"), "{err}");
    assert!(core.sends.borrow().is_empty());

    // Record native Stop -> core team compact submits one `/compact`.
    let stop = json!({"session_id":"worker-session","cwd":setup.base(),"hook_event_name":"Stop"});
    feedback::ingest(
        &setup.base().join("registry"),
        &setup.instance("worker"),
        &AgentKind::Codex,
        &serde_json::to_vec(&stop).unwrap(),
    )
    .unwrap();
    let res = team::compact(&setup.team_dir(), "worker", &core).unwrap();
    assert_eq!(res["transport"], "accepted");
    assert_eq!(res["command"], "/compact");
    assert_eq!(res["native_turn"], 0);
    assert_eq!(core.sends.borrow().len(), 1);
    assert_eq!(core.sends.borrow()[0][2], "/compact");

    // Native core status showing `working` rejects even after an earlier Stop.
    let mut busy = CoreCompactProxy::new(&core);
    busy.status_state = Some("working");
    let err = team::compact(&setup.team_dir(), "worker", &busy)
        .unwrap_err()
        .to_string();
    assert!(err.contains("busy or blocked"), "{err}");
    assert_eq!(core.sends.borrow().len(), 1);

    // Core send failure reports SUBMISSION_UNCONFIRMED and never resends.
    let mut fail = CoreCompactProxy::new(&core);
    fail.fail_send = true;
    let err = team::compact(&setup.team_dir(), "worker", &fail)
        .unwrap_err()
        .to_string();
    assert!(err.starts_with(message::SUBMISSION_UNCONFIRMED), "{err}");
    assert!(err.contains("do not automatically resend"), "{err}");
    assert_eq!(fail.sends.get(), 1);
}

#[test]
fn core_team_compact_rechecks_session_after_first_and_final_container_get() {
    // Window 1: session switches during the first terminal.get -> zero sends.
    let setup1 = Setup::new();
    setup1.start().unwrap();
    setup1.session_start("lead", AgentKind::Claude, "lead-session");
    setup1.session_start("worker", AgentKind::Codex, "worker-session");
    let stop1 = json!({"session_id":"worker-session","cwd":setup1.base(),"hook_event_name":"Stop"});
    feedback::ingest(
        &setup1.base().join("registry"),
        &setup1.instance("worker"),
        &AgentKind::Codex,
        &serde_json::to_vec(&stop1).unwrap(),
    )
    .unwrap();
    let core1 = Core::new(&setup1);
    let mut proxy1 = CoreCompactProxy::new(&core1);
    proxy1.halt_on_get = Some((
        1,
        setup1.base().join("registry"),
        setup1.instance("worker"),
        setup1.base(),
    ));
    let err = team::compact(&setup1.team_dir(), "worker", &proxy1)
        .unwrap_err()
        .to_string();
    assert!(err.contains("changed native session"), "{err}");
    assert_eq!(proxy1.sends.get(), 0);
    assert!(core1.sends.borrow().is_empty());

    // Window 2: session switches during the final recheck terminal.get -> one send, unconfirmed.
    let setup2 = Setup::new();
    setup2.start().unwrap();
    setup2.session_start("lead", AgentKind::Claude, "lead-session");
    setup2.session_start("worker", AgentKind::Codex, "worker-session");
    let stop2 = json!({"session_id":"worker-session","cwd":setup2.base(),"hook_event_name":"Stop"});
    feedback::ingest(
        &setup2.base().join("registry"),
        &setup2.instance("worker"),
        &AgentKind::Codex,
        &serde_json::to_vec(&stop2).unwrap(),
    )
    .unwrap();
    let core2 = Core::new(&setup2);
    let mut proxy2 = CoreCompactProxy::new(&core2);
    proxy2.halt_on_get = Some((
        2,
        setup2.base().join("registry"),
        setup2.instance("worker"),
        setup2.base(),
    ));
    let err = team::compact(&setup2.team_dir(), "worker", &proxy2)
        .unwrap_err()
        .to_string();
    assert!(err.starts_with(message::SUBMISSION_UNCONFIRMED), "{err}");
    assert!(err.contains("do not automatically resend"), "{err}");
    assert_eq!(proxy2.sends.get(), 1);
    assert_eq!(core2.sends.borrow().len(), 1);
}

#[test]
fn core_team_compact_uses_if_idle_when_core_reports_idle_and_never_resends_on_mismatch() {
    let setup = Setup::new();
    setup.start().unwrap();
    setup.session_start("lead", AgentKind::Claude, "lead-session");
    setup.session_start("worker", AgentKind::Codex, "worker-session");
    let stop = json!({"session_id":"worker-session","cwd":setup.base(),"hook_event_name":"Stop"});
    feedback::ingest(
        &setup.base().join("registry"),
        &setup.instance("worker"),
        &AgentKind::Codex,
        &serde_json::to_vec(&stop).unwrap(),
    )
    .unwrap();
    let core = Core::new(&setup);

    // Core reporting `idle` passes `--if idle` to terminal.send.
    let mut idle_proxy = CoreCompactProxy::new(&core);
    idle_proxy.status_state = Some("idle");
    let res = team::compact(&setup.team_dir(), "worker", &idle_proxy).unwrap();
    assert_eq!(res["transport"], "accepted");
    let idle_args = idle_proxy.recorded_sends.borrow();
    assert_eq!(idle_args.len(), 1);
    assert_eq!(idle_args[0][2], "/compact");
    assert_eq!(idle_args[0][3], "--if");
    assert_eq!(idle_args[0][4], "idle");

    // If Core rejects `--if idle` because state changed to working, never resend.
    let mut mismatch_proxy = CoreCompactProxy::new(&core);
    mismatch_proxy.status_state = Some("idle");
    mismatch_proxy.reject_if_mismatch = true;
    let err = team::compact(&setup.team_dir(), "worker", &mismatch_proxy)
        .unwrap_err()
        .to_string();
    assert!(err.starts_with(message::SUBMISSION_UNCONFIRMED), "{err}");
    assert!(err.contains("condition_not_met"), "{err}");
    assert!(err.contains("do not automatically resend"), "{err}");
    assert_eq!(mismatch_proxy.sends.get(), 1);

    // Core reporting `done` (e.g. live agy 1.5.32 after turn) keeps unconditional send.
    let mut done_proxy = CoreCompactProxy::new(&core);
    done_proxy.status_state = Some("done");
    let done_res = team::compact(&setup.team_dir(), "worker", &done_proxy).unwrap();
    assert_eq!(done_res["transport"], "accepted");
    let done_args = done_proxy.recorded_sends.borrow();
    assert_eq!(done_args.len(), 1);
    assert_eq!(done_args[0].len(), 3);
    assert_eq!(done_args[0][2], "/compact");
}
