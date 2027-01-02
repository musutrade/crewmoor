//! #78 workstream 2: one team workspace with role-labeled tabs and team-scoped names.
//! A synthetic in-memory Herdr server shared by every role; never the live host.
#[path = "support/common.rs"]
mod common;
use crewmoor::{
    config::{self, AgentKind, Runtime},
    engine, failure,
    native::{Runner, strings},
    process,
    record::Record,
    team,
};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::BTreeMap, fs, os::unix::net::UnixListener, path::PathBuf};

const FIXTURE: &str = env!("CARGO_BIN_EXE_transport-fixture");
const ROLES: [&str; 4] = ["lead", "dev", "audit", "release"];

#[derive(Clone, Debug)]
struct Pane {
    id: String,
    terminal: String,
    label: Option<String>,
}
#[derive(Clone, Debug)]
struct Tab {
    id: String,
    label: String,
    cwd: String,
    env: Vec<String>,
    panes: Vec<Pane>,
}
#[derive(Clone, Debug)]
struct Workspace {
    id: String,
    label: String,
    tabs: Vec<Tab>,
}
#[derive(Default)]
struct State {
    next: usize,
    workspaces: Vec<Workspace>,
    agents: BTreeMap<String, String>,
}
/// One Herdr server: workspaces, tabs, panes and live agent names, as the CLI reports them.
#[derive(Default)]
struct Server {
    state: RefCell<State>,
    calls: RefCell<Vec<Vec<String>>>,
}
fn not_found() -> Box<dyn std::error::Error> {
    Box::new(failure::NativeFailure {
        code: "not_found".into(),
        message: "synthetic target absent".into(),
    })
}
fn flag(args: &[String], name: &str) -> String {
    let at = args.iter().position(|a| a == name).unwrap();
    args[at + 1].clone()
}
fn envs(args: &[String]) -> Vec<String> {
    args.windows(2)
        .filter(|pair| pair[0] == "--env")
        .map(|pair| pair[1].clone())
        .collect()
}
impl State {
    fn id(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }
    fn workspace(&mut self, id: &str) -> Option<&mut Workspace> {
        self.workspaces.iter_mut().find(|w| w.id == id)
    }
    fn new_tab(&mut self, workspace: &str, label: &str, args: &[String]) -> Tab {
        let tab = self.id(&format!("{workspace}:t"));
        let pane = self.id(&format!("{workspace}:p"));
        let terminal = self.id("term");
        Tab {
            id: tab,
            label: label.into(),
            cwd: args
                .iter()
                .position(|a| a == "--cwd")
                .map(|at| args[at + 1].clone())
                .unwrap_or_default(),
            env: envs(args),
            panes: vec![Pane {
                id: pane,
                terminal,
                label: None,
            }],
        }
    }
    fn pane(&self, id: &str) -> Option<(&Workspace, &Tab, &Pane)> {
        for w in &self.workspaces {
            for t in &w.tabs {
                if let Some(p) = t.panes.iter().find(|p| p.id == id) {
                    return Some((w, t, p));
                }
            }
        }
        None
    }
    fn rename_pane(&mut self, id: &str, label: &str) {
        for pane in self
            .workspaces
            .iter_mut()
            .flat_map(|w| w.tabs.iter_mut())
            .flat_map(|t| t.panes.iter_mut())
            .filter(|p| p.id == id)
        {
            pane.label = Some(label.into());
        }
    }
    /// Herdr reclaims the role tab with its only pane; the workspace stays.
    fn close_pane(&mut self, id: &str) {
        for w in &mut self.workspaces {
            for t in &mut w.tabs {
                t.panes.retain(|p| p.id != id);
            }
            w.tabs.retain(|t| !t.panes.is_empty());
        }
        self.agents.retain(|_, pane| *pane != id);
    }
}
fn workspace_info(w: &Workspace) -> Value {
    let panes: usize = w.tabs.iter().map(|t| t.panes.len()).sum();
    json!({"workspace_id":w.id,"number":1,"label":w.label,"focused":false,
        "pane_count":panes,"tab_count":w.tabs.len(),"active_tab_id":"","agent_status":"unknown"})
}
fn pane_info(w: &Workspace, t: &Tab, p: &Pane) -> Value {
    json!({"pane_id":p.id,"terminal_id":p.terminal,"workspace_id":w.id,"tab_id":t.id,
        "focused":false,"agent_status":"unknown","revision":1})
}
fn created(w: &Workspace, t: &Tab) -> Value {
    json!({"tab":{"tab_id":t.id,"workspace_id":w.id,"label":t.label},
        "root_pane":pane_info(w, t, &t.panes[0])})
}
impl Server {
    fn tui(&self, r: &Record, args: &[String]) -> crewmoor::Result<Value> {
        let host = r.config.tui_host().unwrap();
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        match a[..2] {
            ["status", "server"] => {
                Ok(json!({"version":host.server_version,"running":true,"socket":host.socket}))
            }
            ["workspace", _] => self.workspace(args),
            ["tab", _] => self.tab(args),
            ["agent", "start"] => self.agent(args),
            ["pane", _] => self.pane(args),
            _ => Err("unexpected TUI call".into()),
        }
    }
    fn workspace(&self, args: &[String]) -> crewmoor::Result<Value> {
        let mut s = self.state.borrow_mut();
        match args[1].as_str() {
            "create" => {
                let id = s.id("w");
                let tab = s.new_tab(&id, "1", args);
                let w = Workspace {
                    id,
                    label: flag(args, "--label"),
                    tabs: vec![tab.clone()],
                };
                s.workspaces.push(w.clone());
                let mut value = created(&w, &tab);
                value["workspace"] = workspace_info(&w);
                Ok(value)
            }
            "get" => {
                let w = s.workspace(&args[2]).ok_or_else(not_found)?;
                Ok(json!({"workspace":workspace_info(w)}))
            }
            "list" => Ok(
                json!({"workspaces":s.workspaces.iter().map(workspace_info).collect::<Vec<_>>()}),
            ),
            "close" => {
                s.workspace(&args[2]).ok_or_else(not_found)?;
                s.workspaces.retain(|w| w.id != args[2]);
                Ok(json!({}))
            }
            _ => Err("unexpected workspace call".into()),
        }
    }
    fn tab(&self, args: &[String]) -> crewmoor::Result<Value> {
        let mut s = self.state.borrow_mut();
        match args[1].as_str() {
            "create" => {
                let id = flag(args, "--workspace");
                let tab = s.new_tab(&id, &flag(args, "--label"), args);
                let w = s.workspace(&id).ok_or_else(not_found)?;
                w.tabs.push(tab.clone());
                Ok(created(w, &tab))
            }
            "rename" => {
                let tab = s
                    .workspaces
                    .iter_mut()
                    .flat_map(|w| w.tabs.iter_mut())
                    .find(|t| t.id == args[2])
                    .ok_or_else(not_found)?;
                tab.label = args[3].clone();
                Ok(Value::Null)
            }
            _ => Err("unexpected tab call".into()),
        }
    }
    fn agent(&self, args: &[String]) -> crewmoor::Result<Value> {
        let mut s = self.state.borrow_mut();
        let name = args[2].clone();
        let valid = name.len() <= 32
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b));
        assert!(valid, "invalid official agent name {name}");
        if s.agents.contains_key(&name) {
            return Err(Box::new(failure::NativeFailure {
                code: "name_taken".into(),
                message: format!("agent name {name} is taken"),
            }));
        }
        let pane = flag(args, "--pane");
        let (w, t, p) = s.pane(&pane).ok_or_else(not_found)?;
        let mut info = pane_info(w, t, p);
        info["name"] = json!(name);
        s.agents.insert(name, pane);
        Ok(json!({"agent":info}))
    }
    fn pane(&self, args: &[String]) -> crewmoor::Result<Value> {
        let mut s = self.state.borrow_mut();
        let id = if args[1] == "process-info" {
            flag(args, "--pane")
        } else {
            args[2].clone()
        };
        let (w, t, p) = s.pane(&id).ok_or_else(not_found)?;
        match args[1].as_str() {
            "get" => Ok(json!({"pane":pane_info(w, t, p)})),
            "process-info" => Ok(json!({"process_info":{"pane_id":id,"foreground_processes":[]}})),
            "rename" => {
                s.rename_pane(&id, &args[3]);
                Ok(Value::Null)
            }
            "close" => {
                s.close_pane(&id);
                Ok(json!({}))
            }
            _ => Err("unexpected pane call".into()),
        }
    }
    fn count(&self, prefix: &[&str]) -> usize {
        let prefix = strings(prefix);
        self.calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with(&prefix))
            .count()
    }
    fn workspace_named(&self, id: &str) -> Option<Workspace> {
        self.state
            .borrow()
            .workspaces
            .iter()
            .find(|w| w.id == id)
            .cloned()
    }
    /// A user tab created by hand inside an existing workspace.
    fn user_tab(&self, workspace: &str) {
        let mut s = self.state.borrow_mut();
        let tab = s.new_tab(workspace, "mine", &[]);
        s.workspace(workspace).unwrap().tabs.push(tab);
    }
    fn user_workspace(&self) -> String {
        let mut s = self.state.borrow_mut();
        let id = s.id("w");
        let tab = s.new_tab(&id, "mine", &[]);
        s.workspaces.push(Workspace {
            id: id.clone(),
            label: "user".into(),
            tabs: vec![tab],
        });
        id
    }
}
impl Runner for Server {
    fn call(&self, r: &Record, args: &[String]) -> crewmoor::Result<Value> {
        self.calls.borrow_mut().push(args.to_vec());
        self.tui(r, args)
    }
    fn boot(&self, _: &Record) -> crewmoor::Result<process::Identity> {
        Err("an existing host is never booted".into())
    }
}

struct Setup {
    dir: tempfile::TempDir,
    _listener: UnixListener,
    socket: PathBuf,
    server: Server,
}
impl Setup {
    fn new() -> Self {
        let dir = common::directory();
        let socket = dir.path().join("herdr.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        Self {
            dir,
            _listener: listener,
            socket,
            server: Server::default(),
        }
    }
    fn base(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }
    /// Each role runs in its own git-worktree-like directory.
    fn cwd(&self, team: &str, role: &str) -> PathBuf {
        let path = self.base().join(format!("{team}-{role}"));
        fs::create_dir_all(&path).unwrap();
        path
    }
    fn team(&self, name: &str, extra: &str) -> team::Team {
        let mut text = format!(
            r#"team = "{name}"
task = "issue-78"
runtime = "tui"
runtime_binary = "{FIXTURE}"
runtime_version = "herdr 0.9.5"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "lead"
{extra}
[host]
socket = "{socket}"
server_version = "0.9.5"
"#,
            base = self.base().display(),
            socket = self.socket.display(),
        );
        for role in ROLES {
            let agent = if role == "lead" { "claude" } else { "codex" };
            text.push_str(&format!(
                "[[roles]]\nrole = \"{role}\"\ncwd = \"{}\"\nagent = \"{agent}\"\n\
                 agent_executable = \"{FIXTURE}\"\nagent_version = \"fixture 1\"\n",
                self.cwd(name, role).display()
            ));
        }
        let path = self.dir.path().join(format!("{name}.toml"));
        fs::write(&path, text).unwrap();
        team::read(&path).unwrap()
    }
    fn state(&self) -> PathBuf {
        self.base().join("state")
    }
    fn start(&self, team: team::Team) -> crewmoor::Result<Value> {
        team::start(team, &self.state(), &mut no_layout, &mut |cfg, root| {
            engine::launch(cfg, root, &self.server)
        })
    }
    fn team_dir(&self, name: &str) -> PathBuf {
        self.state().join("teams").join(name)
    }
    fn record(&self, name: &str, role: &str) -> Record {
        Record::load(&team::launch_root(&self.team_dir(name), role)).unwrap()
    }
    fn stop(&self, name: &str) -> crewmoor::Result<Value> {
        team::stop(&self.team_dir(name), &mut |root| {
            let mut record = Record::load(root)?;
            let _lock = record.lock()?;
            engine::stop(&mut record, &self.server)?;
            Ok(record)
        })
    }
    fn marker(&self, name: &str, role: &str) -> String {
        let instance = self.record(name, role).config.feedback_instance.unwrap();
        format!("{}={instance}", crewmoor::feedback::INSTANCE_ENV)
    }
}
fn no_layout(_: &crewmoor::app::Binding) -> crewmoor::Result<Value> {
    Err("TUI team must not read an App layout".into())
}

#[test]
fn tui_team_creates_one_labeled_workspace_with_one_role_tab_each() {
    let setup = Setup::new();
    let mut config = setup.team("fq455", "workspace_label = \"FQ 455 团队\"");
    config.roles[0].label = Some("调度 lead".into());
    setup.start(config).unwrap();
    let server = &setup.server;
    assert_eq!(server.count(&["workspace", "create"]), 1);
    assert_eq!(server.count(&["tab", "create"]), 3);
    let state = server.state.borrow();
    assert_eq!(state.workspaces.len(), 1);
    let workspace = &state.workspaces[0];
    assert_eq!(workspace.label, "FQ 455 团队");
    let labels: Vec<_> = workspace.tabs.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "调度 lead",
            "dev · codex",
            "audit · codex",
            "release · codex"
        ]
    );
    for (tab, role) in workspace.tabs.iter().zip(ROLES) {
        let record = setup.record("fq455", role);
        assert_eq!(tab.cwd, setup.cwd("fq455", role).display().to_string());
        assert_eq!(tab.panes[0].label.as_deref(), Some(tab.label.as_str()));
        assert_eq!(record.tui_workspace_id(), Some(workspace.id.as_str()));
        assert_eq!(record.tui_tab_id(), Some(tab.id.as_str()));
        assert_eq!(record.handle.as_deref(), Some(tab.panes[0].id.as_str()));
        assert_eq!(record.tui_workspace_owned(), Some(true));
        assert!(tab.env.contains(&setup.marker("fq455", role)));
        assert_eq!(tab.env.iter().filter(|e| e.contains("INSTANCE")).count(), 1);
        assert_eq!(state.agents[&format!("fq455-{role}")], tab.panes[0].id);
    }
    // Only the dispatcher's default first tab needs renaming; later tabs are created labeled.
    assert_eq!(server.count(&["tab", "rename"]), 1);
    assert_eq!(server.count(&["pane", "rename"]), 4);
    let create = server.calls.borrow();
    let create = create.iter().find(|c| c[0] == "workspace").unwrap();
    assert!(
        !create
            .iter()
            .any(|a| *a == setup.record("fq455", "lead").owner)
    );
    assert_eq!(
        flag(create, "--cwd"),
        setup.cwd("fq455", "lead").display().to_string()
    );
}

#[test]
fn tui_workspace_label_defaults_to_the_team_name_never_the_owner() {
    let setup = Setup::new();
    setup.start(setup.team("plain", "")).unwrap();
    let state = setup.server.state.borrow();
    assert_eq!(state.workspaces.len(), 1);
    assert_eq!(state.workspaces[0].label, "plain");
    assert_eq!(state.workspaces[0].tabs[0].label, "lead · claude");
}

#[test]
fn two_teams_with_the_same_role_names_never_collide_on_agent_names() {
    let setup = Setup::new();
    setup.start(setup.team("alpha", "")).unwrap();
    setup.start(setup.team("beta", "")).unwrap();
    let long = "a-very-long-team-name-xy";
    let other = "a-very-long-team-name-xz";
    setup.start(setup.team(long, "")).unwrap();
    setup.start(setup.team(other, "")).unwrap();
    let state = setup.server.state.borrow();
    assert_eq!(state.workspaces.len(), 4);
    assert_eq!(state.agents.len(), 16);
    assert!(state.agents.contains_key("alpha-dev"));
    assert!(state.agents.contains_key("beta-dev"));
    // Exactly 32 bytes still fits; longer joins use `<role>-<team hash>`.
    assert!(state.agents.contains_key(&format!("{long}-release")));
    let first = config::scoped_name(long, "dispatcher");
    let second = config::scoped_name(other, "dispatcher");
    assert_ne!(first, second);
    assert!(first.starts_with("dispatcher-"));
    assert_eq!(first.len(), 18);
    assert_eq!(config::scoped_name(long, "dev"), format!("{long}-dev"));
    assert!(config::scoped_name("9team", "dev").starts_with("dev-"));
    assert_eq!(config::scoped_name("alpha", "dev"), "alpha-dev");
}

#[test]
fn team_stop_closes_the_owned_workspace_only_after_its_last_role() {
    let setup = Setup::new();
    setup.start(setup.team("own", "")).unwrap();
    let id = setup
        .record("own", "lead")
        .tui_workspace_id()
        .unwrap()
        .to_owned();
    setup.server.calls.borrow_mut().clear();
    setup.stop("own").unwrap();
    let calls = setup.server.calls.borrow();
    let closes: Vec<_> = calls
        .iter()
        .enumerate()
        .filter(|(_, c)| c[1] == "close")
        .map(|(i, c)| (i, c[0].clone()))
        .collect();
    assert_eq!(closes.len(), 5);
    assert_eq!(closes[4].1, "workspace");
    assert!(closes[..4].iter().all(|(_, kind)| kind == "pane"));
    assert!(setup.server.workspace_named(&id).is_none());
    assert!(setup.server.state.borrow().agents.is_empty());
}

#[test]
fn team_stop_never_closes_a_workspace_holding_a_user_tab() {
    let setup = Setup::new();
    setup.start(setup.team("shared", "")).unwrap();
    let id = setup
        .record("shared", "lead")
        .tui_workspace_id()
        .unwrap()
        .to_owned();
    setup.server.user_tab(&id);
    setup.stop("shared").unwrap();
    assert_eq!(setup.server.count(&["workspace", "close"]), 0);
    let left = setup.server.workspace_named(&id).unwrap();
    assert_eq!(left.tabs.len(), 1);
    assert_eq!(left.tabs[0].label, "mine");
}

#[test]
fn external_workspace_receives_role_tabs_and_is_never_renamed_or_closed() {
    let setup = Setup::new();
    let id = setup.server.user_workspace();
    let mut config = setup.team("guest", "");
    let mut host = config.tui_host().unwrap().clone();
    host.workspace_id = Some(id.clone());
    config.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
        host: Some(host),
        workspace_label: None,
    });
    setup.start(config).unwrap();
    assert_eq!(setup.server.count(&["workspace", "create"]), 0);
    assert_eq!(setup.server.count(&["workspace", "get"]), 4);
    assert_eq!(
        setup.server.count(&["tab", "create", "--workspace", &id]),
        4
    );
    assert_eq!(setup.server.count(&["tab", "rename"]), 0);
    for role in ROLES {
        let record = setup.record("guest", role);
        assert_eq!(record.tui_workspace_owned(), Some(false));
        assert_eq!(record.tui_workspace_id(), Some(id.as_str()));
    }
    setup.server.calls.borrow_mut().clear();
    setup.stop("guest").unwrap();
    assert_eq!(setup.server.count(&["pane", "close"]), 4);
    assert_eq!(setup.server.count(&["workspace"]), 0);
    let left = setup.server.workspace_named(&id).unwrap();
    assert_eq!((left.label.as_str(), left.tabs.len()), ("user", 1));
    // A missing external workspace is refused before any tab is created.
    let setup = Setup::new();
    let mut config = setup.team("absent", "");
    let mut missing_host = config.tui_host().unwrap().clone();
    missing_host.workspace_id = Some("w404".into());
    config.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
        host: Some(missing_host),
        workspace_label: None,
    });
    let error = setup.start(config).unwrap_err().to_string();
    assert!(error.contains("role lead start failed"));
    assert_eq!(setup.server.count(&["tab"]), 0);
}

#[test]
fn labels_and_workspace_ids_are_validated_before_any_write() {
    let setup = Setup::new();
    for bad in ["", " lead", "--flag", "a\nb", "a\u{7f}b", &"长".repeat(65)] {
        let mut config = setup.team("bad", "");
        config.roles[1].label = Some(bad.into());
        assert!(config.validate().is_err(), "{bad:?}");
        let mut config = setup.team("bad", "");
        let host = config.tui_host().cloned();
        config.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
            host,
            workspace_label: Some(bad.into()),
        });
        assert!(config.validate().is_err(), "{bad:?}");
    }
    let mut config = setup.team("bad", "");
    config.roles[1].label = Some("审计 audit · v2".into());
    let host = config.tui_host().cloned();
    config.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
        host,
        workspace_label: Some("长".repeat(64)),
    });
    config.validate().unwrap();
    for bad in ["", "w 1", "--x", "w1;rm"] {
        let mut config = setup.team("bad", "");
        let mut host = config.tui_host().unwrap().clone();
        host.workspace_id = Some(bad.into());
        config.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
            host: Some(host),
            workspace_label: None,
        });
        assert!(config.validate().is_err(), "{bad:?}");
    }
    let mut config = setup.team("bad", "");
    config.runtime = Runtime::Core;
    config.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
        app_target: Some(setup.base().join("app-target.toml")),
    });
    config.validate().unwrap();
    config.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
        host: None,
        workspace_label: Some("x".into()),
    });
    assert!(config.validate().is_err());
    config.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
        app_target: Some(setup.base().join("app-target.toml")),
    });
    config.roles[0].label = Some("x".into());
    config.validate().unwrap();
    config.roles[0].label = Some("--bad".into());
    assert!(config.validate().is_err());
    assert!(!setup.team_dir("bad").exists());
}

#[test]
fn tui_rename_commands_accept_the_official_empty_success_output() {
    for args in [["pane", "run"], ["pane", "rename"], ["tab", "rename"]] {
        assert!(crewmoor::native::empty_success(&strings(&args)));
    }
    for args in [
        vec!["tab", "create"],
        vec!["workspace", "rename"],
        vec!["pane"],
    ] {
        assert!(!crewmoor::native::empty_success(&strings(&args)));
    }
}

#[test]
fn single_private_launch_labels_its_workspace_tab_and_pane_readably() {
    let (_dir, r, fake) = common::launch(Runtime::Tui);
    let calls = fake.calls.borrow();
    let create = calls
        .iter()
        .find(|c| c[..2] == strings(&["workspace", "create"]))
        .unwrap();
    assert_eq!(flag(create, "--label"), "test-team");
    assert!(calls.contains(&strings(&["tab", "rename", "w1:t1", "probe · codex"])));
    assert!(calls.contains(&strings(&["pane", "rename", "w1:p1", "probe · codex"])));
    assert_eq!(r.tui_workspace_owned(), Some(true));
    assert_eq!(r.tui_tab_id(), Some("w1:t1"));
}

#[test]
fn older_records_without_ownership_keep_closing_their_own_workspace() {
    let setup = Setup::new();
    setup.start(setup.team("legacy", "")).unwrap();
    for role in ROLES {
        let root = team::launch_root(&setup.team_dir("legacy"), role);
        let path = root.join("record.json");
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let state = value["host_state"].as_object_mut().unwrap();
        state.remove("workspace_owned");
        state.remove("tab_id");
        fs::write(&path, value.to_string()).unwrap();
        let record = Record::load(&root).unwrap();
        assert_eq!(
            (record.tui_workspace_owned(), record.tui_tab_id()),
            (None, None)
        );
    }
    setup.stop("legacy").unwrap();
    assert_eq!(setup.server.count(&["workspace", "close"]), 1);
}

/// The existing App core for one role: a clean holder process per fake.
struct Core<'a>(&'a common::Fake);
impl Runner for Core<'_> {
    fn call(&self, r: &Record, args: &[String]) -> crewmoor::Result<Value> {
        self.0.call(r, args)
    }
    fn boot(&self, _r: &Record) -> crewmoor::Result<process::Identity> {
        process::identity(common::child_pid(&self.0.child).ok_or("missing host")?)
    }
}
fn clean_host() -> std::process::Child {
    use std::io::Read;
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

#[test]
fn core_multi_worktree_team_shares_one_space_with_distinct_tabs_and_names() {
    let setup = Setup::new();
    let socket = setup.base().join("existing.sock");
    let _core = UnixListener::bind(&socket).unwrap();
    let target = setup.base().join("app-target.toml");
    fs::write(
        &target,
        format!(
            "session = \"app-stable\"\nsocket = \"{}\"\ncore_id = \"own-core\"\nmachine = \"user-machine\"\n",
            socket.display()
        ),
    )
    .unwrap();
    let mut config = setup.team("fqcore", "");
    config.runtime = Runtime::Core;
    config.runtime_version = "hc 0.1.15".into();
    config.host_spec = Some(crewmoor::host::spec::HostTeamConfig::HerdrCore {
        app_target: Some(target),
    });
    for role in &mut config.roles {
        role.agent = AgentKind::Codex;
        role.agent_args = strings(&["--no-alt-screen"]);
    }
    let fakes: Vec<common::Fake> = (0..4)
        .map(|index| {
            let mut fake = common::Fake::default();
            fake.index = index;
            *fake.child.borrow_mut() = Some(clean_host());
            fake
        })
        .collect();
    let mut next = 0;
    team::start(
        config,
        &setup.state(),
        &mut |_| Err("auto placement reads the layout in each launch".into()),
        &mut |cfg, root| {
            let fake = &fakes[next];
            next += 1;
            engine::launch(cfg, root, &Core(fake))
        },
    )
    .unwrap();
    let records: Vec<_> = ROLES.iter().map(|r| setup.record("fqcore", r)).collect();
    let lead = records[0].core_project().cloned().unwrap();
    let mut tabs = Vec::new();
    let mut names = Vec::new();
    for ((record, fake), role) in records.iter().zip(&fakes).zip(ROLES) {
        let project = record.core_project().unwrap();
        assert_eq!(project.space_id, lead.space_id);
        assert_eq!(project.id, lead.id);
        assert_eq!(project.cwd, setup.cwd("fqcore", role));
        tabs.push(project.tab_id.clone());
        let calls = fake.calls.borrow();
        let run = calls.iter().find(|c| c[0] == "run").unwrap();
        let (method, params) = crewmoor::app::request(record, run).unwrap();
        assert_eq!(method, "terminal.run");
        assert_eq!(params["labels"]["herdr.space"], json!(lead.space_id));
        assert_eq!(params["labels"]["herdr.tab"], json!(project.tab_id));
        assert_eq!(params["labels"]["crewmoor-role"], role);
        assert_eq!(params["labels"]["crewmoor-project"], json!(lead.id));
        names.push(params["name"].as_str().unwrap().to_owned());
        let cli = crewmoor::core::launch_args(record).unwrap();
        assert_eq!(flag(&cli, "--name"), format!("fqcore-{role}"));
        assert!(cli.contains(&format!("crewmoor-role={role}")));
    }
    tabs.sort();
    tabs.dedup();
    assert_eq!(tabs.len(), 4);
    assert_eq!(
        names,
        [
            "fqcore-lead",
            "fqcore-dev",
            "fqcore-audit",
            "fqcore-release"
        ]
    );
}
