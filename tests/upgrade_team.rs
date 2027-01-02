//! Issue #78 controlled synthetic team: each role's Agent runs from its own installed
//! copy, the disk is upgraded after `team start`, and bind, message send, Stop Hook
//! forwarding, inspect and stop still succeed. Replacement and session change are refused.
#[path = "support/common.rs"]
mod common;
use crewmoor::{
    Result,
    config::{AgentKind, Runtime},
    engine, feedback,
    message::{self, Binding, Message, Native},
    native::Runner,
    process,
    record::Record,
    team,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Read},
    os::unix::{fs::symlink, net::UnixListener},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

const FIXTURE: &str = env!("CARGO_BIN_EXE_transport-fixture");

#[derive(Clone, Copy)]
enum Upgrade {
    /// Antigravity: the running file is renamed to `.old`, then that file is deleted.
    RenameOld,
    /// OpenCode/#62: the file is deleted and reinstalled at the same path.
    Deleted,
    /// Claude/Codex: a version symlink is switched and the old target removed.
    Symlink,
}
/// One role's installed executable: the configured path and the real file it runs.
struct Install {
    configured: PathBuf,
    target: PathBuf,
}
impl Install {
    fn new(root: &Path, name: &str, upgrade: Upgrade) -> Self {
        let configured = root.join("bin").join(name);
        let target = match upgrade {
            Upgrade::Symlink => root.join("versions/1").join(name),
            _ => configured.clone(),
        };
        copy(&target);
        if matches!(upgrade, Upgrade::Symlink) {
            fs::create_dir_all(configured.parent().unwrap()).unwrap();
            symlink(&target, &configured).unwrap();
        }
        Self { configured, target }
    }
    fn upgrade(&self, upgrade: Upgrade) {
        match upgrade {
            Upgrade::RenameOld => {
                let old = self.target.with_extension("1764900000000000000.old");
                fs::rename(&self.target, &old).unwrap();
                copy(&self.target);
                fs::remove_file(old).unwrap();
            }
            Upgrade::Deleted => {
                fs::remove_file(&self.target).unwrap();
                copy(&self.target);
            }
            Upgrade::Symlink => {
                let next = self.target.parent().unwrap().with_file_name("2");
                let next = next.join(self.target.file_name().unwrap());
                copy(&next);
                fs::remove_file(&self.configured).unwrap();
                symlink(&next, &self.configured).unwrap();
                fs::remove_file(&self.target).unwrap();
            }
        }
    }
}
fn copy(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::copy(FIXTURE, path).unwrap();
}
/// The official start request spawns the configured Agent; the fake then reports its pid.
fn spawn(program: &Path, cwd: &Path) -> Result<Child> {
    let mut command = Command::new(program);
    command
        .arg("hold")
        .env("CREWMOOR_TRANSPORT_HANDSHAKE", "1")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = retry(&mut command)?;
    let mut byte = [0];
    child.stdout.take().ok_or("pipe")?.read_exact(&mut byte)?;
    Ok(child)
}
/// A parallel test's fork may briefly hold a just-copied file open for writing.
fn retry(command: &mut Command) -> Result<Child> {
    for _ in 0..100 {
        match command.spawn() {
            Err(error) if error.kind() == ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            child => return Ok(child?),
        }
    }
    Err("executable stayed busy".into())
}
/// Delegates to the shared fake, but the Agent (and a private server) run installed copies.
struct Installed<'a> {
    fake: &'a common::Fake,
    server: Option<PathBuf>,
}
impl Installed<'_> {
    fn of(fake: &common::Fake) -> Installed<'_> {
        Installed { fake, server: None }
    }
}
fn replace(slot: &std::cell::RefCell<Option<Child>>, child: Child) -> Result<()> {
    if let Some(mut fixture) = slot.borrow_mut().replace(child) {
        fixture.kill()?;
        fixture.wait()?;
    }
    Ok(())
}
impl Runner for Installed<'_> {
    fn call(&self, r: &Record, args: &[String]) -> Result<Value> {
        let value = self.fake.call(r, args)?;
        if matches!(args.first().map(String::as_str), Some("agent" | "run")) {
            replace(
                &self.fake.agent,
                spawn(&r.config.agent_executable, &r.config.cwd)?,
            )?;
        }
        Ok(value)
    }
    fn boot(&self, r: &Record) -> Result<process::Identity> {
        let fixture = self.fake.boot(r)?;
        let Some(server) = &self.server else {
            return Ok(fixture);
        };
        let child = spawn(server, &r.config.cwd)?;
        let identity = process::identity(child.id())?;
        replace(&self.fake.child, child)?;
        Ok(identity)
    }
}
struct Setup {
    dir: tempfile::TempDir,
    _listener: UnixListener,
    socket: PathBuf,
    fakes: Vec<common::Fake>,
    installs: Vec<Install>,
    upgrade: Upgrade,
}
impl Setup {
    fn new(upgrade: Upgrade) -> Self {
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
        let base = dir.path().canonicalize().unwrap();
        let installs = vec![
            Install::new(&base, "claude", upgrade),
            Install::new(&base, "codex", upgrade),
        ];
        Self {
            dir,
            _listener: listener,
            socket,
            fakes,
            installs,
            upgrade,
        }
    }
    fn base(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }
    fn team(&self) -> team::Team {
        let text = format!(
            r#"team = "upgrade"
task = "issue-78"
runtime = "tui"
runtime_binary = "{FIXTURE}"
runtime_version = "herdr 0.9.5"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "lead"
[host]
socket = "{socket}"
server_version = "0.9.5"
[[roles]]
role = "lead"
cwd = "{base}"
agent = "claude"
agent_executable = "{lead}"
agent_version = "fixture 1"
[[roles]]
role = "worker"
cwd = "{base}"
agent = "codex"
agent_executable = "{worker}"
agent_version = "fixture 1"
"#,
            base = self.base().display(),
            socket = self.socket.display(),
            lead = self.installs[0].configured.display(),
            worker = self.installs[1].configured.display(),
        );
        let path = self.dir.path().join("team.toml");
        fs::write(&path, text).unwrap();
        team::read(&path).unwrap()
    }
    fn start(&self) {
        let mut next = 0;
        team::start(
            self.team(),
            self.dir.path(),
            &mut no_layout,
            &mut |cfg, root| {
                let runner = Installed::of(&self.fakes[next]);
                next += 1;
                engine::launch(cfg, root, &runner)
            },
        )
        .unwrap();
    }
    fn upgrade(&self) {
        for install in &self.installs {
            install.upgrade(self.upgrade);
        }
    }
    fn team_dir(&self) -> PathBuf {
        self.dir.path().join("teams/upgrade")
    }
    fn fake(&self, role: &str) -> &common::Fake {
        &self.fakes[usize::from(role == "worker")]
    }
    fn record(&self, role: &str) -> Record {
        Record::load(&team::launch_root(&self.team_dir(), role)).unwrap()
    }
    fn instance(&self, role: &str) -> String {
        let path = self.team_dir().join(format!("roles/{role}/context.json"));
        let context: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        context["instance"].as_str().unwrap().into()
    }
    fn native_state(&self) {
        let mut state = json!({"processes":{}});
        for role in ["lead", "worker"] {
            let kind = self.record(role).config.agent.executable_name();
            let fake = self.fake(role);
            let pane = fake.pane_id();
            let mut agent = json!({"agent":kind,"pane_id":pane,
                "terminal_id":fake.terminal_id(),"workspace_id":fake.workspace_id()});
            if kind == "claude" {
                agent["agent_session"] = json!({"kind":"id","value":"lead-session"});
            }
            state[&pane] = agent;
            state["processes"][&pane] = json!([{"name":kind,"pid":common::child_pid(&fake.agent)}]);
        }
        fs::write(self.socket.with_extension("json"), state.to_string()).unwrap();
    }
    fn session(&self, role: &str, kind: AgentKind, session: &str, source: &str) -> bool {
        let input = json!({"session_id":session,"cwd":self.base(),
            "hook_event_name":"SessionStart","source":source});
        let registry = self.base().join("registry");
        let bytes = serde_json::to_vec(&input).unwrap();
        feedback::ingest(&registry, &self.instance(role), &kind, &bytes).is_ok()
    }
    fn bind(&self) -> Binding {
        assert!(self.session("lead", AgentKind::Claude, "lead-session", "startup"));
        assert!(self.session("worker", AgentKind::Codex, "worker-session", "startup"));
        let result = team::bind(&self.team_dir(), "worker", &Native).unwrap();
        let path = result["binding"].as_str().unwrap();
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }
    fn inspect(&self, role: &str) -> Result<Record> {
        let mut record = self.record(role);
        let _lock = record.lock()?;
        engine::inspect(&mut record, self.fake(role))?;
        Ok(record)
    }
    fn stop(&self) -> Result<Value> {
        team::stop(&self.team_dir(), &mut |root| {
            let mut record = Record::load(root)?;
            let _lock = record.lock()?;
            let fake = self.fake(&record.config.role);
            engine::stop(&mut record, fake)?;
            Ok(record)
        })
    }
    fn stop_hook(&self) -> feedback::HookOutcome {
        let payload =
            json!({"session_id":"worker-session","cwd":self.base(),"hook_event_name":"Stop"});
        feedback::process_hook_event(
            "codex",
            &self.base().join("registry"),
            &self.instance("worker"),
            &serde_json::to_vec(&payload).unwrap(),
            &Native,
        )
    }
}
fn no_layout(_: &crewmoor::app::Binding) -> Result<Value> {
    Err("TUI team must not read an App layout".into())
}
fn message(from: &str, to: &str) -> Message {
    Message {
        id: format!("{from}-to-{to}"),
        from: from.into(),
        to: to.into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "synthetic after a disk upgrade".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    }
}
fn assert_executables_moved(setup: &Setup) {
    for role in ["lead", "worker"] {
        let record = setup.record(role);
        let image = record.agent_image.as_ref().unwrap();
        let process = record.agent_process.as_ref().unwrap();
        assert_eq!(process.image(), Some((image.dev, image.ino)));
        let current = process::identity(process.pid).unwrap();
        assert_ne!(
            current.executable, image.path,
            "{role} disk path must have moved"
        );
        assert!(process.same_process(&current));
    }
}
fn upgraded_team_keeps_working(upgrade: Upgrade) {
    let setup = Setup::new(upgrade);
    setup.start();
    setup.upgrade();
    assert_executables_moved(&setup);
    setup.native_state();
    // team bind after the upgrade, then both directions, Stop forwarding and inspect.
    let binding = setup.bind();
    for (from, to) in [("worker", "lead"), ("lead", "worker")] {
        let note = message(from, to);
        let sent = message::send(&binding, &note, &Native).unwrap();
        assert_eq!(sent.transport, "accepted");
    }
    let outcome = setup.stop_hook();
    assert!(outcome.recorded);
    assert_eq!(outcome.forward_error, None);
    for role in ["lead", "worker"] {
        let record = setup.inspect(role).unwrap();
        assert!(record.process_verified, "{role}");
    }
    let stopped = setup.stop().unwrap();
    for index in 0..2 {
        assert_eq!(
            stopped["roles"][index]["result"],
            "target-stopped-host-retained"
        );
    }
}

#[test]
fn antigravity_style_rename_to_old_never_blocks_the_live_team() {
    upgraded_team_keeps_working(Upgrade::RenameOld);
}

#[test]
fn opencode_style_deleted_executable_never_blocks_the_live_team() {
    upgraded_team_keeps_working(Upgrade::Deleted);
}

#[test]
fn claude_and_codex_style_version_switch_never_blocks_the_live_team() {
    upgraded_team_keeps_working(Upgrade::Symlink);
}

#[test]
fn upgraded_team_still_refuses_session_change_and_a_restarted_agent() {
    let setup = Setup::new(Upgrade::RenameOld);
    setup.start();
    setup.upgrade();
    setup.native_state();
    let binding = setup.bind();
    // `/clear` changes the native session: still refused after the upgrade.
    assert!(!setup.session("worker", AgentKind::Codex, "after-clear", "clear"));
    let error = message::send(&binding, &message("worker", "lead"), &Native).unwrap_err();
    assert!(error.to_string().contains("session"), "{error}");
    // A restarted Agent (new PID, new binary) in the same pane is refused with both identities.
    let setup = Setup::new(Upgrade::Deleted);
    setup.start();
    setup.upgrade();
    setup.native_state();
    let binding = setup.bind();
    let worker = setup.fake("worker");
    let restarted = spawn(&setup.installs[1].configured, &setup.base()).unwrap();
    let old = worker.agent.borrow_mut().replace(restarted);
    drop(old.map(|mut child| child.kill().and_then(|()| child.wait())));
    setup.native_state();
    let error = message::send(&binding, &message("lead", "worker"), &Native)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("bound Agent process changed; refusing message"),
        "{error}"
    );
    assert!(error.contains("expected(pid="), "{error}");
    assert!(error.contains("actual(pid="), "{error}");
    let inspected = setup.inspect("worker").unwrap_err().to_string();
    assert!(
        inspected.contains("Agent executable changed"),
        "{inspected}"
    );
}

#[test]
fn runtime_drift_and_missing_agent_path_refuse_before_writes_while_agent_version_drift_passes() {
    let setup = Setup::new(Upgrade::RenameOld);
    let mut drifted = setup.team();
    drifted.roles[1].agent_version = Some("fixture 0".into());
    drifted.roles[0].agent_version = None;
    let mut asked = Vec::new();
    team::preflight(&drifted, &mut |path: &Path| {
        asked.push(path.to_path_buf());
        Ok("herdr 0.9.5".into())
    })
    .unwrap();
    assert_eq!(asked, vec![PathBuf::from(FIXTURE)]);

    let mut runtime = setup.team();
    runtime.runtime_version = "herdr 0.9.4".into();
    let error = team::preflight(&runtime, &mut |_: &Path| Ok("herdr 0.9.5".into()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("runtime version changed"), "{error}");

    // Explicit deleted historical path fails preflight before any write and never falls back to PATH.
    let mut broken = setup.team();
    let dead_path = setup.base().join("versions/deleted/codex");
    broken.roles[1].agent_executable = dead_path.clone();
    let error = team::preflight(&broken, &mut |_: &Path| Ok("herdr 0.9.5".into()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("role worker"), "{error}");
    assert!(error.contains(&dead_path.display().to_string()), "{error}");

    assert_cli_rejects_broken_explicit_path_without_path_fallback(&setup, &dead_path);
}

fn assert_cli_rejects_broken_explicit_path_without_path_fallback(setup: &Setup, dead_path: &Path) {
    let config = setup.dir.path().join("broken-path.toml");
    let text = fs::read_to_string(setup.dir.path().join("team.toml")).unwrap();
    let text = text
        .replace(
            "runtime_version = \"herdr 0.9.5\"",
            "runtime_version = \"fixture 1\"",
        )
        .replace(
            &setup.installs[1].configured.display().to_string(),
            &dead_path.display().to_string(),
        );
    fs::write(&config, text).unwrap();
    let state = setup.dir.path().join("state");
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["team", "start"])
        .arg(&config)
        .arg(&state)
        .env("PATH", setup.base().join("bin"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("role worker"), "{stderr}");
    assert!(
        stderr.contains(&dead_path.display().to_string()),
        "{stderr}"
    );
    assert!(!state.exists());
    assert!(
        setup
            .fakes
            .iter()
            .all(|fake| fake.calls.borrow().is_empty())
    );
}

#[test]
fn private_core_server_and_agent_replaced_on_disk_keep_inspect_and_stop() {
    let (dir, mut cfg, fake) = common::setup(Runtime::Core);
    let base = dir.path().canonicalize().unwrap();
    let agent = Install::new(&base, "codex", Upgrade::Deleted);
    let server = Install::new(&base, "hc", Upgrade::Deleted);
    cfg.agent_executable = agent.configured.clone();
    let runner = Installed {
        fake: &fake,
        server: Some(server.configured.clone()),
    };
    let mut record = engine::launch(cfg, &dir.path().join("i"), &runner).unwrap();
    assert!(record.process_verified);
    agent.upgrade(Upgrade::Deleted);
    server.upgrade(Upgrade::RenameOld);
    let host = record.server.clone().unwrap();
    let moved = process::identity(host.pid).unwrap().executable;
    assert!(moved.to_string_lossy().ends_with(" (deleted)"));
    engine::inspect(&mut record, &runner).unwrap();
    assert!(record.process_verified);
    engine::stop(&mut record, &runner).unwrap();
    assert_eq!(record.phase, crewmoor::record::Phase::Stopped);
}

#[test]
fn records_saved_before_issue_78_keep_the_exact_path_rule() {
    let (_dir, mut record, fake) = common::launch(Runtime::Tui);
    assert!(record.agent_image.is_some());
    record.agent_image = None;
    let process = record.agent_process.as_mut().unwrap();
    process.exe_dev = None;
    process.exe_ino = None;
    engine::inspect(&mut record, &fake).unwrap();
    let process = record.agent_process.as_mut().unwrap();
    process.exe_dev = None;
    process.exe_ino = None;
    process.executable = "/old/install/codex".into();
    let error = engine::inspect(&mut record, &fake).unwrap_err().to_string();
    assert!(
        error.contains("Agent process replaced; refusing adoption"),
        "{error}"
    );
}

#[test]
fn symlink_upgrade_between_generate_and_start_launches_new_version_for_ordinary_and_opencode() {
    let dir = common::directory();
    let base = dir.path().canonicalize().unwrap();
    let socket = dir.path().join("herdr.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let bin = base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let herdr = setup_discovery_herdr(&bin, &socket);
    let claude = Install::new(&base, "claude", Upgrade::Symlink);
    let codex = Install::new(&base, "codex", Upgrade::Symlink);
    let opencode = install_opencode_symlink(&base);

    let generated_path = base.join("generated.toml");
    generate_symlink_team(
        &base,
        &socket,
        &herdr,
        &claude.configured,
        &codex.configured,
        &opencode.configured,
        &generated_path,
    );
    let generated = team::read(&generated_path).unwrap();
    assert_eq!(generated.roles[0].agent_executable, claude.configured);
    assert_eq!(generated.roles[1].agent_executable, codex.configured);
    assert_eq!(generated.roles[2].agent_executable, opencode.configured);
    assert!(generated.roles.iter().all(|r| r.agent_version.is_none()));

    // Upgrade every symlink from version 1 to version 2 and remove version 1 completely.
    claude.upgrade(Upgrade::Symlink);
    codex.upgrade(Upgrade::Symlink);
    upgrade_opencode_symlink(&opencode);
    let expected_claude = process::Executable::capture(&claude.configured).unwrap();
    let expected_codex = process::Executable::capture(&codex.configured).unwrap();
    let expected_opencode = process::Executable::capture(&opencode.configured).unwrap();
    assert!(!claude.target.exists());
    assert!(!codex.target.exists());
    assert!(!opencode.target.exists());

    let fakes: Vec<_> = (0..3)
        .map(|index| {
            let mut fake = common::Fake::default();
            fake.index = index;
            fake
        })
        .collect();
    *fakes[2].no_agent.borrow_mut() = true;
    let mut shell = Command::new("/bin/sh")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut next = 0;
    let started = team::start(generated, dir.path(), &mut no_layout, &mut |cfg, root| {
        let idx = next;
        next += 1;
        if cfg.agent == AgentKind::OpenCode {
            let runner = ShellFake {
                fake: &fakes[idx],
                shell_pid: shell.id(),
            };
            engine::launch(cfg, root, &runner)
        } else {
            let runner = Installed::of(&fakes[idx]);
            engine::launch(cfg, root, &runner)
        }
    })
    .unwrap();
    drop(shell.stdin.take());
    let _ = shell.wait();
    let team_dir = PathBuf::from(started["team_dir"].as_str().unwrap());
    let lead_rec = Record::load(&team::launch_root(&team_dir, "lead")).unwrap();
    let worker_rec = Record::load(&team::launch_root(&team_dir, "worker")).unwrap();
    let oc_rec = Record::load(&team::launch_root(&team_dir, "oc")).unwrap();
    assert_eq!(lead_rec.agent_image.as_ref(), Some(&expected_claude));
    assert_eq!(worker_rec.agent_image.as_ref(), Some(&expected_codex));
    assert_eq!(oc_rec.native_image.as_ref(), Some(&expected_opencode));
    assert_ne!(oc_rec.agent_image.as_ref(), Some(&expected_opencode));
}

struct ShellFake<'a> {
    fake: &'a common::Fake,
    shell_pid: u32,
}
impl Runner for ShellFake<'_> {
    fn boot(&self, r: &Record) -> Result<process::Identity> {
        self.fake.boot(r)
    }
    fn call(&self, r: &Record, args: &[String]) -> Result<Value> {
        let mut value = self.fake.call(r, args)?;
        if args.len() >= 2 && args[0] == "pane" && args[1] == "process-info" {
            value["process_info"]["shell_pid"] = json!(self.shell_pid);
        }
        Ok(value)
    }
}

fn setup_discovery_herdr(bin: &Path, socket: &Path) -> PathBuf {
    let herdr = bin.join("herdr");
    fs::copy(FIXTURE, &herdr).unwrap();
    fs::write(
        herdr.with_extension("discovery.json"),
        serde_json::to_vec(&json!({
            "version": "herdr 0.9.5",
            "status": {
                "status": "running",
                "running": true,
                "version": "0.9.5",
                "socket": socket,
                "session": null
            }
        }))
        .unwrap(),
    )
    .unwrap();
    herdr
}

fn install_opencode_symlink(base: &Path) -> Install {
    let configured = base.join("bin/opencode");
    let target = base.join("versions/1/opencode");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_opencode-fixture"), &target).unwrap();
    symlink(&target, &configured).unwrap();
    Install { configured, target }
}

fn upgrade_opencode_symlink(install: &Install) {
    let next = install
        .target
        .parent()
        .unwrap()
        .with_file_name("2")
        .join("opencode");
    fs::create_dir_all(next.parent().unwrap()).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_opencode-fixture"), &next).unwrap();
    fs::remove_file(&install.configured).unwrap();
    symlink(&next, &install.configured).unwrap();
    fs::remove_file(&install.target).unwrap();
}

fn generate_symlink_team(
    base: &Path,
    socket: &Path,
    herdr: &Path,
    claude: &Path,
    codex: &Path,
    opencode: &Path,
    output_path: &Path,
) {
    let template = base.join("template.toml");
    let doc = json!({
        "team": "symlink-upgrade",
        "task": "issue-124",
        "runtime": "tui",
        "runtime_binary": herdr,
        "host": {"socket": socket},
        "feedback_registry": base.join("registry"),
        "evidence": "synthetic",
        "dispatcher": "lead",
        "roles": [
            {"role": "lead", "cwd": base, "agent": "claude", "agent_executable": claude},
            {"role": "worker", "cwd": base, "agent": "codex", "agent_executable": codex},
            {"role": "oc", "cwd": base, "agent": "opencode", "agent_executable": opencode}
        ]
    });
    fs::write(&template, toml::to_string(&doc).unwrap()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["team", "generate"])
        .arg(&template)
        .args(["--output", output_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn pre_launch_version_observation_deduplicates_handles_errors_and_never_backfills_config() {
    use std::os::unix::fs::PermissionsExt;
    let setup = Setup::new(Upgrade::RenameOld);
    let base = setup.base();

    // Two different symlinks to the same real binary are probed only once.
    let shared_target = base.join("shared-bin");
    fs::copy(FIXTURE, &shared_target).unwrap();
    let link_a = base.join("link-a");
    let link_b = base.join("link-b");
    symlink(&shared_target, &link_a).unwrap();
    symlink(&shared_target, &link_b).unwrap();
    let mut team = setup.team();
    team.roles[0].agent_executable = link_a;
    team.roles[1].agent_executable = link_b;
    let mut calls = Vec::new();
    let observed = team::observe_agent_versions(&team, &mut |path| {
        calls.push(path.to_path_buf());
        Some("observed 2.0".into())
    });
    assert_eq!(calls.len(), 1);
    assert_eq!(
        observed.get(&shared_target.canonicalize().unwrap()),
        Some(&Some("observed 2.0".into()))
    );
    let mut missing_team = setup.team();
    missing_team.roles[0].agent_executable = base.join("absent-agent");
    assert_eq!(
        team::observe_agent_versions(&missing_team, &mut |_| Some("v".into())).len(),
        1
    );

    // Single-instance launch records observed_agent_cli_version without rewriting caller Registration.
    assert_single_launch_preserves_caller_registration(&base);

    // Timeout, non-zero exit, empty output, and control characters all resolve to None.
    let scripts = [
        ("slow", "#!/bin/sh\nsleep 1\necho slow\n"),
        ("fail", "#!/bin/sh\nexit 1\n"),
        ("empty", "#!/bin/sh\nprintf '   \\n'\n"),
        ("ctrl", "#!/bin/sh\nprintf 'line1\\nline2\\n'\n"),
    ];
    for (name, body) in scripts {
        let path = base.join(format!("probe-{name}.sh"));
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            crewmoor::native::observe_agent_version_within(
                &path,
                std::time::Duration::from_millis(50),
            ),
            None,
            "{name} must observe None without blocking"
        );
    }

    // Starting a team with a failing --version binary and legacy role.agent_version succeeds,
    // preserves historical config untouched, and records None in context.json and record.json.
    *setup.fakes[1].no_agent.borrow_mut() = true;
    let mut start_team = setup.team();
    start_team.roles[0].agent_version = Some("legacy 0.1".into());
    start_team.roles[1].agent_executable = base.join("probe-fail.sh");
    start_team.roles[1].agent_version = Some("legacy 0.2".into());
    let mut next = 0;
    let started = team::start(
        start_team,
        setup.dir.path(),
        &mut no_layout,
        &mut |cfg, root| {
            let idx = next;
            next += 1;
            if idx == 0 {
                let runner = Installed::of(&setup.fakes[idx]);
                engine::launch(cfg, root, &runner)
            } else {
                engine::launch(cfg, root, &setup.fakes[idx])
            }
        },
    )
    .unwrap();
    let team_dir = PathBuf::from(started["team_dir"].as_str().unwrap());
    let saved_team: team::Team =
        serde_json::from_slice(&fs::read(team_dir.join("team.json")).unwrap()).unwrap();
    assert_eq!(
        saved_team.roles[0].agent_version.as_deref(),
        Some("legacy 0.1")
    );
    assert_eq!(
        saved_team.roles[1].agent_version.as_deref(),
        Some("legacy 0.2")
    );
    let lead_ctx: feedback::Context =
        serde_json::from_slice(&fs::read(team_dir.join("roles/lead/context.json")).unwrap())
            .unwrap();
    let worker_ctx: feedback::Context =
        serde_json::from_slice(&fs::read(team_dir.join("roles/worker/context.json")).unwrap())
            .unwrap();
    assert_eq!(
        lead_ctx.registration.agent_version.as_deref(),
        Some("fixture 1")
    );
    assert_eq!(worker_ctx.registration.agent_version, None);
    let lead_rec = Record::load(&team::launch_root(&team_dir, "lead")).unwrap();
    let worker_rec = Record::load(&team::launch_root(&team_dir, "worker")).unwrap();
    assert_eq!(lead_rec.config.agent_version.as_deref(), Some("legacy 0.1"));
    assert_eq!(
        lead_rec.observed_agent_cli_version.as_deref(),
        Some("fixture 1")
    );
    assert_eq!(
        worker_rec.config.agent_version.as_deref(),
        Some("legacy 0.2")
    );
    assert_eq!(worker_rec.observed_agent_cli_version, None);
}

fn assert_single_launch_preserves_caller_registration(base: &Path) {
    let registry = base.join("single-registry");
    let ctx = feedback::register(
        &registry,
        feedback::Registration {
            team: "single".into(),
            role: "probe".into(),
            task: "issue-124".into(),
            cwd: base.to_path_buf(),
            agent: AgentKind::Codex,
            agent_version: Some("caller-pinned 0.1".into()),
            evidence: feedback::Evidence::Synthetic,
            native_session_id: None,
        },
    )
    .unwrap();
    let ctx_path = registry
        .join("instances")
        .join(&ctx.instance)
        .join("context.json");
    let before = fs::read(&ctx_path).unwrap();
    let (dir, mut cfg, fake) = common::setup(Runtime::Tui);
    cfg.feedback_registry = Some(registry);
    cfg.feedback_instance = Some(ctx.instance);
    cfg.agent_version = Some("legacy-cfg 0.1".into());
    let record = engine::launch_with_observed(
        cfg,
        &dir.path().join("single"),
        &fake,
        Some("observed 3.0".into()),
    )
    .unwrap();
    assert_eq!(
        record.observed_agent_cli_version.as_deref(),
        Some("observed 3.0")
    );
    assert_eq!(
        record.config.agent_version.as_deref(),
        Some("legacy-cfg 0.1")
    );
    assert_eq!(fs::read(&ctx_path).unwrap(), before);
    let mut bad_native = common::config(dir.path(), Runtime::Tui);
    bad_native.runtime_version = "wrong-runtime".into();
    assert!(engine::launch_native(bad_native, &dir.path().join("bad-native")).is_err());
}
