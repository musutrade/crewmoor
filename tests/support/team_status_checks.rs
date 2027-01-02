//! Integration tests for Issue #125 (`crewmoor team status` read-only snapshot).
use super::common;
use crewmoor::{
    config::AgentKind,
    engine,
    feedback::{self, Evidence},
    message::{Binding, Native},
    native::Runner,
    process,
    record::Record,
    team,
    tool_policy::{Guard, Policy},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::Command,
};

const FIXTURE: &str = env!("CARGO_BIN_EXE_transport-fixture");
const CREWMOOR: &str = env!("CARGO_BIN_EXE_crewmoor");

fn no_layout(_: &crewmoor::app::Binding) -> crewmoor::Result<Value> {
    Ok(json!({}))
}

struct TuiTeam {
    dir: tempfile::TempDir,
    _listener: UnixListener,
    socket: PathBuf,
    fakes: Vec<common::Fake>,
}

impl TuiTeam {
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
            dir,
            _listener: listener,
            socket,
            fakes,
        }
    }

    fn base(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn registry(&self) -> PathBuf {
        self.base().join("registry")
    }

    fn team_dir(&self) -> PathBuf {
        self.dir.path().join("teams/status-tui")
    }

    fn start(&self) {
        let team_cfg = self.team_config();
        let mut next = 0;
        team::start(
            team_cfg,
            self.dir.path(),
            &mut no_layout,
            &mut |cfg, root| {
                let fake = &self.fakes[next];
                next += 1;
                engine::launch(cfg, root, fake)
            },
        )
        .unwrap();
    }

    fn team_config(&self) -> team::Team {
        let text = format!(
            r#"team = "status-tui"
task = "issue-125"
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
agent_args = ["--no-alt-screen"]
initial_prompt = "SECRET_INITIAL_PROMPT_WORKER"
message_constraint = "SECRET_CONSTRAINT_TEXT"
[[roles]]
role = "lead"
cwd = "{base}"
agent = "claude"
agent_executable = "{FIXTURE}"
initial_prompt = "SECRET_INITIAL_PROMPT_LEAD"
"#,
            base = self.base().display(),
            socket = self.socket.display(),
        );
        let path = self.dir.path().join("team.toml");
        fs::write(&path, text).unwrap();
        team::read(&path).unwrap()
    }

    fn instance(&self, role: &str) -> String {
        let path = self.team_dir().join(format!("roles/{role}/context.json"));
        let ctx: feedback::Context = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        ctx.instance
    }

    fn ingest_hook(&self, role: &str, agent: &AgentKind, session: &str, event: &str) {
        let body = json!({
            "session_id": session,
            "cwd": self.base(),
            "hook_event_name": event,
            "source": "startup"
        });
        feedback::ingest(
            &self.registry(),
            &self.instance(role),
            agent,
            &serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
    }

    fn write_native_state(&self, lead_session: &str, _worker_session: &str) {
        let mut state = json!({"processes":{}});
        for (index, role) in ["lead", "worker"].into_iter().enumerate() {
            let record = Record::load(&team::launch_root(&self.team_dir(), role)).unwrap();
            let kind = record.config.agent.executable_name();
            let fake = &self.fakes[index];
            let pane = fake.pane_id();
            let mut agent = json!({
                "agent": kind,
                "pane_id": pane,
                "terminal_id": fake.terminal_id(),
                "workspace_id": fake.workspace_id()
            });
            if kind == "claude" {
                agent["agent_session"] = json!({"kind": "id", "value": lead_session});
            }
            state[&pane] = agent;
            state["processes"][&pane] =
                json!([{"name": kind, "pid": common::child_pid(&fake.agent)}]);
        }
        fs::write(self.socket.with_extension("json"), state.to_string()).unwrap();
    }
}

fn run_status_cli(args: &[&str], trusted_checker: Option<&Path>) -> std::process::Output {
    let mut cmd = Command::new(CREWMOOR);
    cmd.arg("team").arg("status").args(args);
    cmd.env_remove("TOOL_RULE_HOOK_EXECUTABLE");
    if let Some(checker) = trusted_checker {
        cmd.env("TOOL_RULE_HOOK_EXECUTABLE", checker);
    }
    cmd.output().unwrap()
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    collect_tree(root, root, &mut out);
    out
}

fn collect_tree(root: &Path, current: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(current).unwrap() {
        let path = entry.unwrap().path();
        let rel = path.strip_prefix(root).unwrap().display().to_string();
        if path.is_dir() {
            out.insert(format!("{rel}/"), Vec::new());
            collect_tree(root, &path, out);
        } else {
            out.insert(rel, fs::read(&path).unwrap());
        }
    }
}

fn set_tree_mode(root: &Path, dir_mode: u32) {
    let mut dirs = Vec::new();
    collect_dirs(root, &mut dirs);
    if dir_mode == 0o700 {
        for dir in &dirs {
            fs::set_permissions(dir, fs::Permissions::from_mode(dir_mode)).unwrap();
        }
    } else {
        for dir in dirs.iter().rev() {
            fs::set_permissions(dir, fs::Permissions::from_mode(dir_mode)).unwrap();
        }
    }
}

fn collect_dirs(current: &Path, out: &mut Vec<PathBuf>) {
    out.push(current.to_path_buf());
    for entry in fs::read_dir(current).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_dirs(&path, out);
        }
    }
}

pub fn tui_readonly_zero_write_sanitized_and_cli_flags() {
    let setup = TuiTeam::new();
    setup.start();
    setup.ingest_hook("lead", &AgentKind::Claude, "lead-ses-1", "SessionStart");
    setup.ingest_hook("lead", &AgentKind::Claude, "lead-ses-1", "Stop");
    setup.ingest_hook("worker", &AgentKind::Codex, "worker-ses-1", "SessionStart");
    feedback::report(
        &setup.registry(),
        &setup.instance("worker"),
        "worker-ses-1",
        "agent",
        "progress",
        "SECRET_BUSINESS_REPORT_BODY",
    )
    .unwrap();
    setup.write_native_state("lead-ses-1", "worker-ses-1");
    team::bind(&setup.team_dir(), "worker", &Native).unwrap();

    remove_operation_locks(&setup);
    let team_before = tree_snapshot(&setup.team_dir());
    let reg_before = tree_snapshot(&setup.registry());
    assert!(!setup.registry().join("agy-tickets").exists());

    set_tree_mode(&setup.team_dir(), 0o500);
    set_tree_mode(&setup.registry(), 0o500);
    let dir_str = setup.team_dir().to_str().unwrap().to_owned();
    let default_out = run_status_cli(&[&dir_str], None);
    let json_out = run_status_cli(&[&dir_str, "--json"], None);
    let compact_out = run_status_cli(&[&dir_str, "--compact"], None);
    set_tree_mode(&setup.team_dir(), 0o700);
    set_tree_mode(&setup.registry(), 0o700);

    assert!(default_out.status.success());
    assert!(json_out.status.success());
    assert!(compact_out.status.success());
    assert_eq!(default_out.stdout, json_out.stdout);
    assert_eq!(team_before, tree_snapshot(&setup.team_dir()));
    assert_eq!(reg_before, tree_snapshot(&setup.registry()));
    assert!(!setup.registry().join("agy-tickets").exists());

    assert_tui_status_json(&json_out.stdout);
    assert_tui_status_compact(&compact_out.stdout);
    assert_bad_status_cli_flags(&dir_str);
}

fn remove_operation_locks(setup: &TuiTeam) {
    for role in ["lead", "worker"] {
        let inst = setup.instance(role);
        let lock = setup
            .registry()
            .join(format!("instances/{inst}/operation.lock"));
        let _ = fs::remove_file(lock);
    }
}

fn assert_tui_status_json(stdout: &[u8]) {
    let doc: Value = serde_json::from_slice(stdout).unwrap();
    assert_eq!(doc["incomplete"], false);
    assert_eq!(doc["runtime"], "tui");
    let roles = doc["roles"].as_array().unwrap();
    assert_eq!(roles.len(), 2);
    assert_eq!(roles[0]["role"], "lead");
    assert_eq!(roles[0]["is_dispatcher"], true);
    assert_eq!(roles[0]["agent_state"], "unknown");
    assert_eq!(roles[0]["capabilities"]["idle_gate"], "hook_only");
    assert_eq!(
        roles[0]["capabilities"]["session_integrity"],
        "pre_submit_check"
    );
    assert_eq!(roles[0]["capabilities"]["has_delivery_hold_window"], false);
    assert_eq!(
        roles[0]["capabilities"]["supports_interactive_compact"],
        true
    );
    assert_eq!(roles[0]["launch"]["facts_scope"], "recorded_at_launch");
    assert_eq!(roles[0]["launch"]["phase"], "observed");
    assert_eq!(roles[0]["binding"]["status"], "not_applicable");
    assert_eq!(roles[1]["role"], "worker");
    assert_eq!(roles[1]["binding"]["status"], "consistent");
    assert_eq!(
        roles[1]["feedback"]["latest_business_report"]["event"],
        "progress"
    );
    assert_no_secrets_leaked(&doc.to_string());
}

fn assert_tui_status_compact(stdout: &[u8]) {
    let text = String::from_utf8(stdout.to_vec()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].starts_with("lead (claude) "));
    assert!(lines[0].contains("binding=not_applicable"));
    assert!(lines[1].starts_with("worker (codex) "));
    assert!(lines[1].contains("binding=consistent"));
    assert_no_secrets_leaked(&text);
}

fn assert_no_secrets_leaked(text: &str) {
    for secret in [
        "SECRET_INITIAL_PROMPT_WORKER",
        "SECRET_INITIAL_PROMPT_LEAD",
        "SECRET_CONSTRAINT_TEXT",
        "SECRET_BUSINESS_REPORT_BODY",
        "\"events\":",
        "\"native\":",
        "--no-alt-screen",
    ] {
        assert!(!text.contains(secret), "leaked {secret}");
    }
}

fn assert_bad_status_cli_flags(dir_str: &str) {
    for bad in [
        vec![dir_str, "--compact", "--json"],
        vec![dir_str, "--compact", "--compact"],
        vec![dir_str, "--json", "--json"],
        vec![dir_str, "--unknown"],
        vec![dir_str, "extra"],
        vec![],
    ] {
        let out = run_status_cli(&bad, None);
        assert!(!out.status.success(), "expected failure for {bad:?}");
    }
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
    child
}

pub fn core_four_agents_antigravity_tickets_and_opencode_events() {
    let dir = common::directory();
    let socket = dir.path().join("core.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let fakes = make_core_fakes(4);
    let team_cfg = build_four_agent_core_team(dir.path(), &socket);
    let mut next = 0;
    let mut core_layout = |_: &crewmoor::app::Binding| {
        Ok(
            json!({"version":1,"value":{"spaces":[{"id":"sp-existing","tabs":[{"id":"tb-existing"}]}]}}),
        )
    };
    team::start(team_cfg, dir.path(), &mut core_layout, &mut |cfg, root| {
        let host = CoreHost(&fakes[next]);
        next += 1;
        launch_core_role(cfg, root, &host)
    })
    .unwrap();

    let team_dir = dir.path().join("teams/core-quad");
    let registry = dir.path().canonicalize().unwrap().join("registry");
    seed_four_agent_facts(&team_dir, &registry);
    assert_four_agent_status(&team_dir, &registry);
    assert_malformed_pending_ticket_marks_incomplete(&team_dir, &registry);
}

fn launch_core_role(
    cfg: crewmoor::config::Config,
    root: &Path,
    host: &CoreHost<'_>,
) -> crewmoor::Result<Record> {
    let mut record = prepare_core_record(cfg, root)?;
    replace_opencode_alias(&record)?;
    engine::start_prepared(&mut record, host)?;
    Ok(record)
}

fn prepare_core_record(mut cfg: crewmoor::config::Config, root: &Path) -> crewmoor::Result<Record> {
    cfg.resolve_target()?;
    let record = Record::prepare(cfg, root)?;
    crewmoor::opencode::prepare::prepare(&record)?;
    Ok(record)
}

fn replace_opencode_alias(record: &Record) -> crewmoor::Result<()> {
    if record.config.agent == AgentKind::OpenCode {
        let alias = crewmoor::opencode::prepare::alias(record);
        fs::remove_file(&alias)?;
        std::os::unix::fs::symlink(FIXTURE, alias)?;
    }
    Ok(())
}

fn make_core_fakes(count: usize) -> Vec<common::Fake> {
    (0..count)
        .map(|index| {
            let mut fake = common::Fake::default();
            fake.index = index;
            *fake.child.borrow_mut() = Some(spawn_hold_host());
            fake
        })
        .collect()
}

fn build_four_agent_core_team(root: &Path, socket: &Path) -> team::Team {
    let base = root.canonicalize().unwrap();
    let target = format!(
        "session = \"app-stable\"\nsocket = \"{}\"\ncore_id = \"own-core\"\n\
         machine = \"user-machine\"\nspace_id = \"user-machine/sp-existing\"\ntab_id = \"tb-existing\"\n",
        socket.display()
    );
    let app_target = root.join("app-target.toml");
    fs::write(&app_target, target).unwrap();
    let text = format!(
        r#"team = "core-quad"
task = "issue-125"
runtime = "core"
runtime_binary = "{FIXTURE}"
runtime_version = "hc 0.1.15"
app_target = "{target}"
feedback_registry = "{base}/registry"
evidence = "synthetic"
dispatcher = "lead"
[[roles]]
role = "lead"
cwd = "{base}"
agent = "antigravity"
agent_executable = "{FIXTURE}"
[[roles]]
role = "dev"
cwd = "{base}"
agent = "claude"
agent_executable = "{FIXTURE}"
[[roles]]
role = "audit"
cwd = "{base}"
agent = "codex"
agent_executable = "{FIXTURE}"
[[roles]]
role = "release"
cwd = "{base}"
agent = "opencode"
agent_executable = "{FIXTURE}"
"#,
        base = base.display(),
        target = app_target.display(),
    );
    let path = root.join("team.toml");
    fs::write(&path, text).unwrap();
    team::read(&path).unwrap()
}

fn role_instance(team_dir: &Path, role: &str) -> String {
    let path = team_dir.join(format!("roles/{role}/context.json"));
    let ctx: feedback::Context = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    ctx.instance
}

fn seed_four_agent_facts(team_dir: &Path, registry: &Path) {
    let lead_inst = role_instance(team_dir, "lead");
    let cwd = team_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap();
    let agy_start = json!({"conversationId":"agy-conv-1","cwd":cwd,"hookEventName":"SessionStart"});
    feedback::ingest(
        registry,
        &lead_inst,
        &AgentKind::Antigravity,
        &serde_json::to_vec(&agy_start).unwrap(),
    )
    .unwrap();
    let ticket_dir = registry.join("agy-tickets");
    fs::create_dir_all(&ticket_dir).unwrap();
    fs::set_permissions(&ticket_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let expired_ticket = json!({
        "recipient_instance": lead_inst,
        "expected_conversation_id": "agy-conv-1",
        "message_id": "m1",
        "envelope": "SECRET_TICKET_ENVELOPE",
        "created_ms": 1,
        "expires_ms": 2
    });
    fs::write(
        ticket_dir.join("tok1.pending"),
        serde_json::to_vec(&expired_ticket).unwrap(),
    )
    .unwrap();

    let audit_inst = role_instance(team_dir, "audit");
    let audit_dir = registry.join(format!("instances/{audit_inst}"));
    fs::write(audit_dir.join("session-rejected.flag"), b"1").unwrap();

    let rel_inst = role_instance(team_dir, "release");
    let rel_dir = registry.join(format!("instances/{rel_inst}"));
    fs::write(rel_dir.join("native-session.json"), b"\"oc-ses-1\"").unwrap();
    let oc_ev1 = json!({"received_ms":10,"source":"native-api","event":"session.create","native_session_id":"oc-ses-1","native":{}});
    let oc_ev2 = json!({"received_ms":20,"source":"native-sse","event":"session.idle","native_session_id":"oc-ses-1","native":{}});
    fs::write(
        rel_dir.join("events.jsonl"),
        format!("{oc_ev1}\n{oc_ev2}\n"),
    )
    .unwrap();
}

fn assert_four_agent_status(team_dir: &Path, registry: &Path) {
    let out = run_status_cli(&[team_dir.to_str().unwrap(), "--json"], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("SECRET_TICKET_ENVELOPE"));
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["runtime"], "core");
    assert_eq!(doc["incomplete"], false);
    let roles = doc["roles"].as_array().unwrap();
    assert_eq!(roles[0]["antigravity_pending_tickets"]["status"], "present");
    assert_eq!(roles[0]["antigravity_pending_tickets"]["has_pending"], true);
    assert_eq!(
        roles[0]["capabilities"]["session_integrity"],
        "pre_invocation_atomic"
    );
    assert_eq!(roles[0]["capabilities"]["idle_gate"], "native_if_idle");
    assert_eq!(roles[0]["capabilities"]["has_delivery_hold_window"], true);
    assert_eq!(
        roles[0]["capabilities"]["supports_native_working_report"],
        true
    );
    assert_eq!(
        roles[0]["capabilities"]["supports_interactive_compact"],
        true
    );
    assert_eq!(
        roles[3]["capabilities"]["supports_interactive_compact"],
        false
    );
    assert_eq!(
        roles[1]["capabilities"]["supports_interactive_compact"],
        true
    );
    assert!(registry.join("agy-tickets/tok1.pending").is_file());
    assert_eq!(roles[1]["feedback"]["session_registered"], false);
    assert_eq!(roles[1]["binding"]["status"], "unbound");
    assert_eq!(roles[2]["feedback"]["halt"]["status"], "halted");
    assert_eq!(
        roles[3]["feedback"]["latest_native_event"]["source"],
        "native-sse"
    );
    assert_eq!(
        roles[3]["feedback"]["latest_native_event"]["event"],
        "session.idle"
    );
}

fn assert_malformed_pending_ticket_marks_incomplete(team_dir: &Path, registry: &Path) {
    // Shared agy-tickets/ fault isolation: a corrupt or FIFO `.pending` file must be skipped
    // without blocking or marking unrelated teams incomplete.
    let _ = fs::remove_file(registry.join("agy-tickets/tok1.pending"));
    fs::write(registry.join("agy-tickets/bad.pending"), b"not-json").unwrap();
    let out = run_status_cli(&[team_dir.to_str().unwrap()], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("skipping corrupt or unreadable pending ticket")
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["incomplete"], false);
    assert_eq!(
        doc["roles"][0]["antigravity_pending_tickets"]["status"],
        "none"
    );
    assert_eq!(
        doc["roles"][3]["feedback"]["latest_native_event"]["event"],
        "session.idle"
    );

    // Unpaired FIFO `.pending` must also be skipped without blocking.
    fs::remove_file(registry.join("agy-tickets/bad.pending")).unwrap();
    let fifo = registry.join("agy-tickets/fifo.pending");
    make_fifo(&fifo);
    let out_fifo = run_status_cli(&[team_dir.to_str().unwrap()], None);
    assert!(
        out_fifo.status.success(),
        "{}",
        String::from_utf8_lossy(&out_fifo.stderr)
    );
    let doc_fifo: Value = serde_json::from_slice(&out_fifo.stdout).unwrap();
    assert_eq!(doc_fifo["incomplete"], false);
    assert_eq!(
        doc_fifo["roles"][0]["antigravity_pending_tickets"]["status"],
        "none"
    );
    assert_eq!(
        doc_fifo["roles"][3]["feedback"]["latest_native_event"]["event"],
        "session.idle"
    );
}

fn make_fifo(path: &Path) {
    let status = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success(), "mkfifo failed for {}", path.display());
}

pub fn binding_states_partial_conflict_unreadable() {
    let setup = TuiTeam::new();
    setup.start();
    setup.ingest_hook("lead", &AgentKind::Claude, "lead-ses-1", "SessionStart");
    setup.ingest_hook("worker", &AgentKind::Codex, "worker-ses-1", "SessionStart");
    setup.write_native_state("lead-ses-1", "worker-ses-1");

    let snap_unbound = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_unbound.roles[1].binding.status, "unbound");
    assert!(!snap_unbound.incomplete);

    let worker_inst = setup.instance("worker");
    let binding_path = setup.team_dir().join("roles/worker/binding.json");
    let ref_path = setup
        .registry()
        .join(format!("instances/{worker_inst}/binding-ref.json"));

    // Simulate bind --all single-sided residue: binding-ref without binding.json.
    feedback::write_binding_ref(&setup.registry(), &worker_inst, &binding_path).unwrap();
    let snap_ref_only = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_ref_only.roles[1].binding.status, "partial");
    assert_eq!(snap_ref_only.roles[1].binding.has_binding_file, Some(false));
    assert_eq!(snap_ref_only.roles[1].binding.has_binding_ref, Some(true));
    fs::remove_file(&ref_path).unwrap();

    // Full bind -> consistent.
    team::bind(&setup.team_dir(), "worker", &Native).unwrap();
    let saved_ref = fs::read(&ref_path).unwrap();
    let saved_binding = fs::read(&binding_path).unwrap();
    let snap_ok = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_ok.roles[1].binding.status, "consistent");

    // Partial: binding.json without binding-ref.json.
    fs::remove_file(&ref_path).unwrap();
    let snap_bind_only = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_bind_only.roles[1].binding.status, "partial");
    assert_eq!(snap_bind_only.roles[1].binding.has_binding_file, Some(true));
    assert_eq!(snap_bind_only.roles[1].binding.has_binding_ref, Some(false));

    // Conflict: binding-ref pointing to another file, then binding team mismatch.
    assert_binding_conflicts(&setup, &binding_path, &ref_path, &saved_binding, &saved_ref);

    // Unreadable: corrupt binding.json sets incomplete and exits non-zero while preserving lead.
    fs::write(&ref_path, &saved_ref).unwrap();
    fs::write(&binding_path, b"{not-json").unwrap();
    let out = run_status_cli(&[setup.team_dir().to_str().unwrap()], None);
    assert!(!out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["incomplete"], true);
    assert_eq!(doc["roles"][0]["launch"]["phase"], "observed");
    assert_eq!(doc["roles"][1]["binding"]["status"], "unreadable");
    assert_eq!(doc["roles"][1]["errors"][0]["stage"], "binding");
}

fn assert_binding_conflicts(
    setup: &TuiTeam,
    binding_path: &Path,
    ref_path: &Path,
    saved_binding: &[u8],
    saved_ref: &[u8],
) {
    let other_file = setup.base().join("other-binding.json");
    fs::write(&other_file, b"{}").unwrap();
    fs::write(
        ref_path,
        serde_json::to_vec(&json!({"binding": other_file})).unwrap(),
    )
    .unwrap();
    let snap_ref_conflict = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_ref_conflict.roles[1].binding.status, "conflict");

    fs::write(ref_path, saved_ref).unwrap();
    let mut binding: Binding = serde_json::from_slice(saved_binding).unwrap();
    binding.team = "other-team".into();
    fs::write(binding_path, serde_json::to_vec(&binding).unwrap()).unwrap();
    let snap_team_conflict = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_team_conflict.roles[1].binding.status, "conflict");

    let mut peer_bad: Binding = serde_json::from_slice(saved_binding).unwrap();
    peer_bad.config.worker.instance = "00000000000000000000000000000000".into();
    fs::write(binding_path, serde_json::to_vec(&peer_bad).unwrap()).unwrap();
    let snap_peer_conflict = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_peer_conflict.roles[1].binding.status, "conflict");

    let mut ses_bad: Binding = serde_json::from_slice(saved_binding).unwrap();
    ses_bad.worker.native_session = Some("different-session".into());
    fs::write(binding_path, serde_json::to_vec(&ses_bad).unwrap()).unwrap();
    let snap_ses_conflict = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_ses_conflict.roles[1].binding.status, "conflict");
    fs::write(binding_path, saved_binding).unwrap();
}

pub fn partial_launch_ownership_refusal_cross_team_and_corrupt_journal() {
    let setup = TuiTeam::new();
    setup.start();
    setup.ingest_hook("lead", &AgentKind::Claude, "lead-ses-1", "SessionStart");
    setup.ingest_hook("worker", &AgentKind::Codex, "worker-ses-1", "SessionStart");

    assert_team_dir_refusals(&setup);
    assert_report_and_hook_rejections_in_team_status(&setup);
    assert_corrupt_journal_preserves_other_role(&setup);
    assert_cross_team_context_and_partial_launch(&setup);
}

fn assert_team_dir_refusals(setup: &TuiTeam) {
    let missing = setup.base().join("teams/does-not-exist");
    assert!(
        !run_status_cli(&[missing.to_str().unwrap()], None)
            .status
            .success()
    );

    let wrong_name = setup.base().join("teams/wrong-team-name");
    fs::create_dir_all(wrong_name.join("roles")).unwrap();
    fs::copy(
        setup.team_dir().join("team.json"),
        wrong_name.join("team.json"),
    )
    .unwrap();
    let out = run_status_cli(&[wrong_name.to_str().unwrap()], None);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}

fn assert_report_and_hook_rejections_in_team_status(setup: &TuiTeam) {
    let worker_inst = setup.instance("worker");
    assert!(
        feedback::report(
            &setup.registry(),
            &worker_inst,
            "foreign-session",
            "agent",
            "progress",
            "rejected report"
        )
        .is_err()
    );
    assert!(feedback::ingest(&setup.registry(), &worker_inst, &AgentKind::Codex, b"bad").is_err());

    let snap = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert!(!snap.incomplete);
    let fb = snap.roles[1].feedback.as_ref().unwrap();
    assert_eq!(fb.halt.status, "not_halted");
    assert_eq!(
        fb.latest_report_session_rejection.as_ref().unwrap().from,
        "agent-report"
    );
    assert!(fb.latest_hook_rejection.is_some());
}

fn assert_corrupt_journal_preserves_other_role(setup: &TuiTeam) {
    let worker_inst = setup.instance("worker");
    let journal = setup
        .registry()
        .join(format!("instances/{worker_inst}/events.jsonl"));
    let orig = fs::read(&journal).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .unwrap()
        .write_all(b"{\"corrupt\":1}\n")
        .unwrap();

    let out = run_status_cli(&[setup.team_dir().to_str().unwrap()], None);
    assert!(!out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["incomplete"], true);
    assert_eq!(
        doc["roles"][0]["feedback"]["latest_native_event"]["event"],
        "SessionStart"
    );
    assert_eq!(doc["roles"][1]["feedback"]["halt"]["status"], "unknown");
    assert!(
        doc["roles"][1]["feedback"]["journal"]["corrupt_line"]
            .as_u64()
            .is_some()
    );
    assert_eq!(doc["roles"][1]["errors"][0]["stage"], "feedback");
    fs::write(&journal, orig).unwrap();
}

fn assert_cross_team_context_and_partial_launch(setup: &TuiTeam) {
    let ctx_path = setup.team_dir().join("roles/worker/context.json");
    let orig_ctx = fs::read(&ctx_path).unwrap();
    let mut ctx: feedback::Context = serde_json::from_slice(&orig_ctx).unwrap();
    ctx.registration.team = "foreign-team".into();
    fs::write(&ctx_path, serde_json::to_vec(&ctx).unwrap()).unwrap();

    let out = run_status_cli(&[setup.team_dir().to_str().unwrap()], None);
    assert!(!out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["incomplete"], true);
    assert_eq!(doc["roles"][0]["launch"]["phase"], "observed");
    assert_eq!(doc["roles"][1]["errors"][0]["stage"], "context");

    // Partial start: worker never started (no roles/worker directory).
    fs::remove_dir_all(setup.team_dir().join("roles/worker")).unwrap();
    let out_partial = run_status_cli(&[setup.team_dir().to_str().unwrap()], None);
    assert!(out_partial.status.success());
    let doc_partial: Value = serde_json::from_slice(&out_partial.stdout).unwrap();
    assert_eq!(doc_partial["incomplete"], false);
    assert_eq!(doc_partial["roles"][0]["launch"]["status"], "recorded");
    assert_eq!(doc_partial["roles"][1]["launch"]["status"], "not_launched");
    assert_eq!(doc_partial["roles"][1]["binding"]["status"], "unbound");
}

pub fn checker_trust_boundary_and_session_store_states() {
    let setup = TuiTeam::new();
    setup.start();
    let canary = setup.base().join("canary.touched");
    let state_file = setup.base().join("store-state.json");
    let checker = write_canary_checker(&setup.base(), &canary, &state_file);
    let store_dir = setup.base().join("codex-store");
    fs::create_dir(&store_dir).unwrap();
    let rules_path = setup.base().join("rules.json");
    fs::write(&rules_path, "{\"entries\":[]}").unwrap();

    configure_worker_session_store(&setup, &checker, &rules_path, &store_dir, None);
    // Before SessionStart: awaiting_session, canary NOT touched even if trusted!
    let pre_ses = team::status_with_trusted_checker(&setup.team_dir(), Some(&checker)).unwrap();
    assert_eq!(pre_ses.roles[1].session_store.status, "awaiting_session");
    assert!(!canary.exists());

    setup.ingest_hook("worker", &AgentKind::Codex, "worker-ses-1", "SessionStart");

    // UNTRUSTED checker: team.json AND record.json both point to `checker`, yet without
    // independent trust (no env var, or env var pointing elsewhere), checker MUST NOT execute!
    assert_untrusted_checker_never_executes(&setup, &canary);

    // TRUSTED checker: bound, ended, unbound, query_failed, and config_mismatch.
    assert_trusted_store_states(&setup, &checker, &canary, &state_file, &store_dir);
    assert_opencode_trusted_store_and_config_mismatch(
        &setup,
        &checker,
        &rules_path,
        &store_dir,
        &state_file,
    );
}

fn write_canary_checker(base: &Path, canary: &Path, state_file: &Path) -> PathBuf {
    let checker = base.join("canary-checker.py");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, pathlib, sys
pathlib.Path({canary:?}).write_text("EXECUTED", encoding="utf-8")
state = json.loads(pathlib.Path({state:?}).read_text(encoding="utf-8"))
mode = state.get("mode", "unbound")
if mode == "unbound":
    sys.stderr.write("session is unbound\n")
    sys.exit(1)
if mode == "fail":
    sys.stderr.write("SECRET_CHECKER_ERR\n")
    sys.exit(1)
req = json.loads(sys.stdin.read())
print(json.dumps({{"scope": req["scope"], "session": req["session"], "revision": state["revision"], "ended": state["ended"], "rules": None}}))
"#,
        canary = canary.to_str().unwrap(),
        state = state_file.to_str().unwrap(),
    );
    fs::write(&checker, script).unwrap();
    fs::set_permissions(&checker, fs::Permissions::from_mode(0o755)).unwrap();
    checker
}

fn configure_worker_session_store(
    setup: &TuiTeam,
    checker: &Path,
    rules: &Path,
    store: &Path,
    scope: Option<&str>,
) {
    let team_path = setup.team_dir().join("team.json");
    let mut team_doc: team::Team = serde_json::from_slice(&fs::read(&team_path).unwrap()).unwrap();
    let role = team_doc
        .roles
        .iter_mut()
        .find(|r| r.role == "worker")
        .unwrap();
    role.tool_policy = Some(Policy {
        checker: checker.to_path_buf(),
        rules: rules.to_path_buf(),
        opencode_plugin: scope.map(|_| setup.base().join("oc-plugin")),
        session_store: Some(store.to_path_buf()),
        session_scope: scope.map(String::from),
    });
    fs::write(&team_path, serde_json::to_vec_pretty(&team_doc).unwrap()).unwrap();

    let launch = team::launch_root(&setup.team_dir(), "worker");
    let mut record = Record::load(&launch).unwrap();
    record.config.tool_guard = Some(Guard {
        snapshot: setup.base().join("snap.json"),
        checker: checker.to_path_buf(),
        rules: Some(rules.to_path_buf()),
        verifier: Some(PathBuf::from(CREWMOOR)),
        codex_args: None,
        session_store: Some(store.to_path_buf()),
        session_scope: scope.map(String::from),
        settings: None,
        plugin: scope.map(|_| setup.base().join("oc-plugin")),
    });
    record.save().unwrap();
}

fn assert_untrusted_checker_never_executes(setup: &TuiTeam, canary: &Path) {
    let team_dir = setup.team_dir();
    let dir_str = team_dir.to_str().unwrap();
    let out_none = run_status_cli(&[dir_str], None);
    assert!(out_none.status.success());
    let doc_none: Value = serde_json::from_slice(&out_none.stdout).unwrap();
    assert_eq!(doc_none["roles"][1]["session_store"]["status"], "unknown");
    assert!(!canary.exists(), "untrusted checker was executed!");

    let other_bin = Path::new("/bin/true");
    let out_other = run_status_cli(&[dir_str], Some(other_bin));
    assert!(out_other.status.success());
    let doc_other: Value = serde_json::from_slice(&out_other.stdout).unwrap();
    assert_eq!(doc_other["roles"][1]["session_store"]["status"], "unknown");
    assert!(!canary.exists(), "mismatched checker was executed!");
}

fn assert_trusted_store_states(
    setup: &TuiTeam,
    checker: &Path,
    canary: &Path,
    state_file: &Path,
    _store: &Path,
) {
    let team_dir = setup.team_dir();
    let dir_str = team_dir.to_str().unwrap();
    fs::write(state_file, r#"{"mode":"unbound"}"#).unwrap();
    let out_unbound = run_status_cli(&[dir_str], Some(checker));
    let out_text = String::from_utf8_lossy(&out_unbound.stdout);
    let err_text = String::from_utf8_lossy(&out_unbound.stderr);
    assert!(out_unbound.status.success(), "{err_text}");
    assert!(
        canary.exists(),
        "checker did not run; stdout={out_text} stderr={err_text}"
    );
    let doc_unbound: Value = serde_json::from_slice(&out_unbound.stdout).unwrap();
    assert_eq!(
        doc_unbound["roles"][1]["session_store"]["status"],
        "unbound"
    );

    fs::write(state_file, r#"{"mode":"ok","revision":3,"ended":false}"#).unwrap();
    // Trusted query via verified open fd + OS pipes must succeed even with unusable TMPDIR.
    let mut cmd_no_tmp = Command::new(CREWMOOR);
    cmd_no_tmp
        .args(["team", "status", dir_str, "--json"])
        .env("TOOL_RULE_HOOK_EXECUTABLE", checker)
        .env("TMPDIR", "/nonexistent-crewmoor-tmpdir-must-not-be-used");
    let out_bound = cmd_no_tmp.output().unwrap();
    let bound_err = String::from_utf8_lossy(&out_bound.stderr);
    assert!(out_bound.status.success(), "{bound_err}");
    let doc_bound: Value = serde_json::from_slice(&out_bound.stdout).unwrap();
    assert_eq!(doc_bound["roles"][1]["session_store"]["status"], "bound");
    assert_eq!(doc_bound["roles"][1]["session_store"]["revision"], 3);

    fs::write(state_file, r#"{"mode":"ok","revision":4,"ended":true}"#).unwrap();
    let snap_ended = team::status_with_trusted_checker(&setup.team_dir(), Some(checker)).unwrap();
    assert_eq!(snap_ended.roles[1].session_store.status, "ended");
    assert_eq!(snap_ended.roles[1].session_store.revision, Some(4));

    fs::write(state_file, r#"{"mode":"fail"}"#).unwrap();
    let out_fail = run_status_cli(&[dir_str], Some(checker));
    assert!(!out_fail.status.success());
    let fail_stdout = String::from_utf8_lossy(&out_fail.stdout);
    let fail_stderr = String::from_utf8_lossy(&out_fail.stderr);
    assert!(!fail_stdout.contains("SECRET_CHECKER_ERR"), "{fail_stdout}");
    assert!(!fail_stderr.contains("SECRET_CHECKER_ERR"), "{fail_stderr}");
    let doc_fail: Value = serde_json::from_slice(&out_fail.stdout).unwrap();
    assert_eq!(doc_fail["incomplete"], true);
    assert_eq!(
        doc_fail["roles"][1]["session_store"]["status"],
        "query_failed"
    );
    assert_eq!(doc_fail["roles"][1]["errors"][0]["stage"], "session_store");
}

fn assert_opencode_trusted_store_and_config_mismatch(
    setup: &TuiTeam,
    checker: &Path,
    rules: &Path,
    store: &Path,
    state_file: &Path,
) {
    // Switch worker to OpenCode with session_scope to cover OpenCode `session-show` path.
    let team_path = setup.team_dir().join("team.json");
    let mut team_doc: team::Team = serde_json::from_slice(&fs::read(&team_path).unwrap()).unwrap();
    team_doc.roles[0].agent = AgentKind::OpenCode;
    fs::write(&team_path, serde_json::to_vec_pretty(&team_doc).unwrap()).unwrap();
    let launch = team::launch_root(&setup.team_dir(), "worker");
    let mut record = Record::load(&launch).unwrap();
    record.config.agent = AgentKind::OpenCode;
    record.save().unwrap();
    let ctx_path = setup.team_dir().join("roles/worker/context.json");
    let mut ctx: feedback::Context = serde_json::from_slice(&fs::read(&ctx_path).unwrap()).unwrap();
    ctx.registration.agent = AgentKind::OpenCode;
    ctx.registration.evidence = Evidence::Synthetic;
    fs::write(&ctx_path, serde_json::to_vec(&ctx).unwrap()).unwrap();
    let reg_ctx = setup
        .registry()
        .join(format!("instances/{}/context.json", ctx.instance));
    fs::write(&reg_ctx, serde_json::to_vec(&ctx).unwrap()).unwrap();

    configure_worker_session_store(setup, checker, rules, store, Some("oc-realm"));
    fs::write(state_file, r#"{"mode":"ok","revision":2,"ended":false}"#).unwrap();
    let snap_oc = team::status_with_trusted_checker(&setup.team_dir(), Some(checker)).unwrap();
    assert_eq!(snap_oc.roles[1].session_store.status, "bound");
    assert_eq!(snap_oc.roles[1].session_store.revision, Some(2));

    // Config mismatch: change team.json session_scope without changing launch record.
    let mut team_doc: team::Team = serde_json::from_slice(&fs::read(&team_path).unwrap()).unwrap();
    team_doc.roles[0]
        .tool_policy
        .as_mut()
        .unwrap()
        .session_scope = Some("other-realm".into());
    fs::write(&team_path, serde_json::to_vec_pretty(&team_doc).unwrap()).unwrap();
    let snap_bad = team::status_with_trusted_checker(&setup.team_dir(), Some(checker)).unwrap();
    assert!(snap_bad.incomplete);
    assert_eq!(snap_bad.roles[1].session_store.status, "config_mismatch");
}

pub fn failure_paths_sanitize_record_and_journal_secrets() {
    let setup = TuiTeam::new();
    setup.start();
    setup.ingest_hook("lead", &AgentKind::Claude, "lead-ses-1", "SessionStart");
    setup.ingest_hook("worker", &AgentKind::Codex, "worker-ses-1", "SessionStart");

    // (a) Malformed launch/record.json with wrong-type agent_args string must not echo secret.
    let record_path = team::launch_root(&setup.team_dir(), "worker").join("record.json");
    let orig_record = fs::read(&record_path).unwrap();
    let mut bad_record: Value = serde_json::from_slice(&orig_record).unwrap();
    bad_record["config"]["agent_args"] = json!("SECRET_ARG_MARKER");
    fs::write(
        &record_path,
        serde_json::to_vec_pretty(&bad_record).unwrap(),
    )
    .unwrap();

    let team_dir = setup.team_dir();
    let dir_str = team_dir.to_str().unwrap();
    let out_rec = run_status_cli(&[dir_str], None);
    assert!(!out_rec.status.success());
    assert_output_excludes(&out_rec, "SECRET_ARG_MARKER");
    let doc_rec: Value = serde_json::from_slice(&out_rec.stdout).unwrap();
    assert_eq!(doc_rec["incomplete"], true);
    assert_eq!(doc_rec["roles"][0]["launch"]["phase"], "observed");
    assert_eq!(doc_rec["roles"][1]["errors"][0]["stage"], "launch");
    fs::write(&record_path, &orig_record).unwrap();

    // (b) Corrupt events.jsonl line with wrong-type received_ms must not echo secret in stdout/stderr.
    let worker_inst = setup.instance("worker");
    let journal = setup
        .registry()
        .join(format!("instances/{worker_inst}/events.jsonl"));
    fs::OpenOptions::new()
        .append(true)
        .open(&journal)
        .unwrap()
        .write_all(
            b"{\"received_ms\":\"SECRET_JOURNAL_TOKEN\",\"source\":\"native-hook\",\"event\":\"Stop\",\"native_session_id\":\"worker-ses-1\",\"native\":{}}\n",
        )
        .unwrap();

    let out_j = run_status_cli(&[dir_str], None);
    assert!(!out_j.status.success());
    assert_output_excludes(&out_j, "SECRET_JOURNAL_TOKEN");
    let doc_j: Value = serde_json::from_slice(&out_j.stdout).unwrap();
    assert_eq!(doc_j["incomplete"], true);
    assert_eq!(doc_j["roles"][1]["feedback"]["journal"]["corrupt_line"], 2);
}

fn assert_output_excludes(out: &std::process::Output, marker: &str) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stdout.contains(marker), "stdout leaked {marker}: {stdout}");
    assert!(!stderr.contains(marker), "stderr leaked {marker}: {stderr}");
}

pub fn opencode_binding_local_identity_verified() {
    let setup = TuiTeam::new();
    setup.start();
    setup.ingest_hook("lead", &AgentKind::Claude, "lead-ses-1", "SessionStart");
    setup.ingest_hook("worker", &AgentKind::Codex, "worker-ses-1", "SessionStart");
    setup.write_native_state("lead-ses-1", "worker-ses-1");
    team::bind(&setup.team_dir(), "worker", &Native).unwrap();

    let (binding_path, valid_binding) = convert_worker_to_bound_opencode(&setup);
    let snap_ok = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert!(!snap_ok.incomplete);
    assert_eq!(snap_ok.roles[1].binding.status, "consistent");

    // Tamper opencode.instance -> conflict.
    let mut bad_inst: Binding = serde_json::from_slice(&valid_binding).unwrap();
    bad_inst.worker.opencode.as_mut().unwrap().instance = "00000000000000000000000000000000".into();
    fs::write(&binding_path, serde_json::to_vec(&bad_inst).unwrap()).unwrap();
    let snap_inst = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_inst.roles[1].binding.status, "conflict");

    // Tamper opencode.session_id -> conflict.
    let mut bad_ses: Binding = serde_json::from_slice(&valid_binding).unwrap();
    bad_ses.worker.opencode.as_mut().unwrap().session_id = "oc-foreign-ses".into();
    fs::write(&binding_path, serde_json::to_vec(&bad_ses).unwrap()).unwrap();
    let snap_ses = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_ses.roles[1].binding.status, "conflict");

    // Missing opencode block on OpenCode worker -> conflict.
    let mut missing_oc: Binding = serde_json::from_slice(&valid_binding).unwrap();
    missing_oc.worker.opencode = None;
    fs::write(&binding_path, serde_json::to_vec(&missing_oc).unwrap()).unwrap();
    let snap_missing = team::status_with_trusted_checker(&setup.team_dir(), None).unwrap();
    assert_eq!(snap_missing.roles[1].binding.status, "conflict");
}

fn convert_worker_to_bound_opencode(setup: &TuiTeam) -> (PathBuf, Vec<u8>) {
    let team_path = setup.team_dir().join("team.json");
    let mut team_doc: team::Team = serde_json::from_slice(&fs::read(&team_path).unwrap()).unwrap();
    team_doc.roles[0].agent = AgentKind::OpenCode;
    fs::write(&team_path, serde_json::to_vec_pretty(&team_doc).unwrap()).unwrap();

    let launch = team::launch_root(&setup.team_dir(), "worker");
    let mut record = Record::load(&launch).unwrap();
    record.config.agent = AgentKind::OpenCode;
    record.save().unwrap();

    let ctx_path = setup.team_dir().join("roles/worker/context.json");
    let mut ctx: feedback::Context = serde_json::from_slice(&fs::read(&ctx_path).unwrap()).unwrap();
    ctx.registration.agent = AgentKind::OpenCode;
    fs::write(&ctx_path, serde_json::to_vec(&ctx).unwrap()).unwrap();
    let reg_ctx = setup
        .registry()
        .join(format!("instances/{}/context.json", ctx.instance));
    fs::write(&reg_ctx, serde_json::to_vec(&ctx).unwrap()).unwrap();

    let binding_path = setup.team_dir().join("roles/worker/binding.json");
    let mut binding: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();
    binding.worker.context = ctx.clone();
    let id = dummy_identity();
    binding.worker.opencode = Some(crewmoor::opencode::binding::Bound {
        instance: ctx.instance,
        session_id: "worker-ses-1".into(),
        url: "http://127.0.0.1:1".into(),
        version: None,
        launcher: id.clone(),
        server: id.clone(),
        tui: id,
    });
    let bytes = serde_json::to_vec(&binding).unwrap();
    fs::write(&binding_path, &bytes).unwrap();
    (binding_path, bytes)
}

fn dummy_identity() -> process::Identity {
    process::Identity {
        pid: 1,
        start_ticks: "1".into(),
        executable: PathBuf::from(FIXTURE),
        exe_dev: None,
        exe_ino: None,
    }
}

pub fn unpaired_fifos_do_not_block_team_status() {
    let setup = TuiTeam::new();
    setup.start();
    setup.ingest_hook("lead", &AgentKind::Claude, "lead-ses-1", "SessionStart");
    setup.ingest_hook("worker", &AgentKind::Codex, "worker-ses-1", "SessionStart");

    let team_dir = setup.team_dir();
    let dir_str = team_dir.to_str().unwrap();
    let worker_inst = setup.instance("worker");

    // 1. Unpaired FIFO at registry instances/<id>/context.json must not block.
    let reg_ctx = setup
        .registry()
        .join(format!("instances/{worker_inst}/context.json"));
    let orig_reg_ctx = fs::read(&reg_ctx).unwrap();
    fs::remove_file(&reg_ctx).unwrap();
    make_fifo(&reg_ctx);

    let out_ctx = run_status_cli(&[dir_str], None);
    assert!(!out_ctx.status.success());
    let doc_ctx: Value = serde_json::from_slice(&out_ctx.stdout).unwrap();
    assert_eq!(doc_ctx["incomplete"], true);
    assert_eq!(doc_ctx["roles"][0]["launch"]["phase"], "observed");
    assert_eq!(doc_ctx["roles"][1]["errors"][0]["stage"], "context");

    fs::remove_file(&reg_ctx).unwrap();
    fs::write(&reg_ctx, &orig_reg_ctx).unwrap();

    // 2. Unpaired FIFO at active launch ownership binding file must not block.
    let owner_binding = team_dir.join("status-tui.worker.json");
    let orig_owner = fs::read(&owner_binding).unwrap();
    fs::remove_file(&owner_binding).unwrap();
    make_fifo(&owner_binding);

    let out_own = run_status_cli(&[dir_str], None);
    assert!(!out_own.status.success());
    let doc_own: Value = serde_json::from_slice(&out_own.stdout).unwrap();
    assert_eq!(doc_own["incomplete"], true);
    assert_eq!(doc_own["roles"][0]["launch"]["phase"], "observed");
    assert_eq!(doc_own["roles"][1]["errors"][0]["stage"], "launch");

    fs::remove_file(&owner_binding).unwrap();
    fs::write(&owner_binding, &orig_owner).unwrap();
}

pub fn stop_fully_idle_and_readonly_native_context_observation() {
    let dir = common::directory();
    let socket = dir.path().join("core.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    let fakes = make_core_fakes(4);
    let team_cfg = build_four_agent_core_team(dir.path(), &socket);
    let mut next = 0;
    let mut core_layout = |_: &crewmoor::app::Binding| {
        Ok(
            json!({"version":1,"value":{"spaces":[{"id":"sp-existing","tabs":[{"id":"tb-existing"}]}]}}),
        )
    };
    team::start(team_cfg, dir.path(), &mut core_layout, &mut |cfg, root| {
        let host = CoreHost(&fakes[next]);
        next += 1;
        launch_core_role(cfg, root, &host)
    })
    .unwrap();

    let team_dir = dir.path().join("teams/core-quad");
    let base = dir.path().canonicalize().unwrap();
    let registry = base.join("registry");
    let agy_app_data = base.join("agy-app-data");
    let lead_inst = role_instance(&team_dir, "lead");
    let audit_inst = role_instance(&team_dir, "audit");

    let agy_start = json!({"conversationId":"agy-ctx-1","cwd":base,"hookEventName":"SessionStart"});
    feedback::ingest(
        &registry,
        &lead_inst,
        &AgentKind::Antigravity,
        &serde_json::to_vec(&agy_start).unwrap(),
    )
    .unwrap();
    let codex_start = json!({"session_id":"codex-ctx-1","cwd":base,"hook_event_name":"SessionStart","source":"startup"});
    feedback::ingest(
        &registry,
        &audit_inst,
        &AgentKind::Codex,
        &serde_json::to_vec(&codex_start).unwrap(),
    )
    .unwrap();
    let codex_stop = json!({"session_id":"codex-ctx-1","cwd":base,"hook_event_name":"Stop"});
    feedback::ingest(
        &registry,
        &audit_inst,
        &AgentKind::Codex,
        &serde_json::to_vec(&codex_stop).unwrap(),
    )
    .unwrap();

    let agy_log = agy_app_data.join("brain/agy-ctx-1/.system_generated/logs/transcript.jsonl");
    fs::create_dir_all(agy_log.parent().unwrap()).unwrap();
    let planner = json!({
        "step_index": 12,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "input_tokens": 2413,
        "cache_read_tokens": 118000,
        "output_tokens": 640,
        "content": "SECRET_TRANSCRIPT_BODY",
        "thinking": "SECRET_THINKING_BODY"
    });
    fs::write(&agy_log, format!("{planner}\n")).unwrap();

    // 1. Antigravity Stop fullyIdle=false + observed native context (zero writes under 0o500);
    // Codex/Claude/OpenCode report unknown without directory enumeration.
    let agy_stop_busy =
        json!({"conversationId":"agy-ctx-1","cwd":base,"hookEventName":"Stop","fullyIdle":false});
    feedback::ingest(
        &registry,
        &lead_inst,
        &AgentKind::Antigravity,
        &serde_json::to_vec(&agy_stop_busy).unwrap(),
    )
    .unwrap();
    set_tree_mode(&agy_app_data, 0o500);
    let (doc_busy, compact_busy) = run_status_with_agy_root(&team_dir, &agy_app_data);
    set_tree_mode(&agy_app_data, 0o700);

    assert_eq!(doc_busy["incomplete"], false);
    assert_eq!(
        doc_busy["roles"][0]["feedback"]["latest_native_event"]["fully_idle"],
        false
    );
    assert_eq!(doc_busy["roles"][0]["context"]["status"], "observed");
    assert_eq!(
        doc_busy["roles"][0]["context"]["scope"],
        "single_step_native_request_fields_only"
    );
    assert_eq!(
        doc_busy["roles"][0]["context"]["antigravity"]["input_tokens"],
        2413
    );
    assert_eq!(
        doc_busy["roles"][0]["context"]["antigravity"]["cache_read_tokens"],
        118000
    );
    assert_eq!(
        doc_busy["roles"][0]["context"]["antigravity"]["output_tokens"],
        640
    );
    assert_eq!(
        doc_busy["roles"][0]["context"]["antigravity"]["step_index"],
        12
    );
    assert_eq!(doc_busy["roles"][1]["context"]["status"], "unknown");
    assert_eq!(doc_busy["roles"][2]["context"]["status"], "unknown");
    assert_eq!(doc_busy["roles"][3]["context"]["status"], "unknown");
    assert!(compact_busy.contains("event=Stop(native-hook,fully_idle=false)"));
    assert!(compact_busy.contains("ctx=step(idx=12,in=2413,cache_read=118000,out=640)"));
    let codex_line = compact_busy
        .lines()
        .find(|line| line.starts_with("audit (codex) "))
        .unwrap();
    assert!(codex_line.contains("ctx=unknown"));
    for secret in ["SECRET_TRANSCRIPT_BODY", "SECRET_THINKING_BODY"] {
        assert!(!doc_busy.to_string().contains(secret));
        assert!(!compact_busy.contains(secret));
    }

    // 2. Antigravity Stop fullyIdle=true + newer SYSTEM/CHECKPOINT drops stale pre-compaction tokens.
    let agy_stop_idle =
        json!({"conversationId":"agy-ctx-1","cwd":base,"hookEventName":"Stop","fullyIdle":true});
    feedback::ingest(
        &registry,
        &lead_inst,
        &AgentKind::Antigravity,
        &serde_json::to_vec(&agy_stop_idle).unwrap(),
    )
    .unwrap();
    let ckpt = json!({
        "step_index": 13,
        "source": "SYSTEM",
        "type": "CHECKPOINT",
        "status": "DONE",
        "created_at": "2026-12-21T09:10:00Z"
    });
    fs::write(&agy_log, format!("{planner}\n{ckpt}\n")).unwrap();
    let (doc_ckpt, compact_ckpt) = run_status_with_agy_root(&team_dir, &agy_app_data);
    assert_eq!(
        doc_ckpt["roles"][0]["feedback"]["latest_native_event"]["fully_idle"],
        true
    );
    assert_eq!(
        doc_ckpt["roles"][0]["context"]["status"],
        "compacted_awaiting_request"
    );
    assert!(doc_ckpt["roles"][0]["context"]["antigravity"]["input_tokens"].is_null());
    assert_eq!(
        doc_ckpt["roles"][0]["context"]["antigravity"]["checkpoint"]["status"],
        "DONE"
    );
    assert_eq!(
        doc_ckpt["roles"][0]["context"]["antigravity"]["checkpoint"]["created_at"],
        "2026-12-21T09:10:00Z"
    );
    assert!(compact_ckpt.contains("event=Stop(native-hook,fully_idle=true)"));
    assert!(compact_ckpt.contains("ctx=compacted(DONE,awaiting_request)"));

    // 3. Antigravity Stop missing fullyIdle + transcript entry outside 1 MiB tail window -> unknown.
    let agy_stop_missing = json!({"conversationId":"agy-ctx-1","cwd":base,"hookEventName":"Stop"});
    feedback::ingest(
        &registry,
        &lead_inst,
        &AgentKind::Antigravity,
        &serde_json::to_vec(&agy_stop_missing).unwrap(),
    )
    .unwrap();
    let big_pad = format!(
        "{{\"step_index\":14,\"type\":\"GENERIC\",\"content\":\"{}\"}}\n",
        "p".repeat(65_536)
    );
    let mut oversized = format!("{planner}\n");
    for _ in 0..18 {
        oversized.push_str(&big_pad);
    }
    fs::write(&agy_log, oversized).unwrap();
    let (doc_tail, compact_tail) = run_status_with_agy_root(&team_dir, &agy_app_data);
    assert_eq!(doc_tail["incomplete"], false);
    assert!(doc_tail["roles"][0]["feedback"]["latest_native_event"]["fully_idle"].is_null());
    assert_eq!(doc_tail["roles"][0]["context"]["status"], "unknown");
    assert!(compact_tail.contains("event=Stop(native-hook,fully_idle=unknown)"));
    assert!(compact_tail.contains("ctx=unknown"));

    // 4. Symlink and FIFO safety: never attribute foreign session usage or block, never set incomplete.
    assert_antigravity_symlink_and_fifo_degrade_to_unknown(&team_dir, &agy_app_data, &planner);
}

fn assert_antigravity_symlink_and_fifo_degrade_to_unknown(
    team_dir: &Path,
    agy_app_data: &Path,
    planner: &Value,
) {
    let foreign_log =
        agy_app_data.join("brain/foreign-conv/.system_generated/logs/transcript.jsonl");
    fs::create_dir_all(foreign_log.parent().unwrap()).unwrap();
    fs::write(&foreign_log, format!("{planner}\n")).unwrap();

    // Symlink target `transcript.jsonl` -> unknown, incomplete=false.
    let agy_log = agy_app_data.join("brain/agy-ctx-1/.system_generated/logs/transcript.jsonl");
    fs::remove_file(&agy_log).unwrap();
    std::os::unix::fs::symlink(&foreign_log, &agy_log).unwrap();
    let (doc_sym_file, compact_sym_file) = run_status_with_agy_root(team_dir, agy_app_data);
    assert_eq!(doc_sym_file["incomplete"], false);
    assert_eq!(doc_sym_file["roles"][0]["context"]["status"], "unknown");
    assert!(compact_sym_file.contains("ctx=unknown"));

    // Unpaired FIFO at `transcript.jsonl` -> non-blocking unknown, incomplete=false.
    fs::remove_file(&agy_log).unwrap();
    make_fifo(&agy_log);
    let (doc_fifo, _) = run_status_with_agy_root(team_dir, agy_app_data);
    assert_eq!(doc_fifo["incomplete"], false);
    assert_eq!(doc_fifo["roles"][0]["context"]["status"], "unknown");

    // Symlink session directory `brain/agy-ctx-1` -> unknown, incomplete=false.
    let session_dir = agy_app_data.join("brain/agy-ctx-1");
    fs::remove_dir_all(&session_dir).unwrap();
    std::os::unix::fs::symlink(agy_app_data.join("brain/foreign-conv"), &session_dir).unwrap();
    let (doc_sym_dir, _) = run_status_with_agy_root(team_dir, agy_app_data);
    assert_eq!(doc_sym_dir["incomplete"], false);
    assert_eq!(doc_sym_dir["roles"][0]["context"]["status"], "unknown");
}

fn run_status_with_agy_root(team_dir: &Path, agy_app_data: &Path) -> (Value, String) {
    let dir_str = team_dir.to_str().unwrap();
    let mut json_cmd = Command::new(CREWMOOR);
    json_cmd
        .args(["team", "status", dir_str, "--json"])
        .env_remove("TOOL_RULE_HOOK_EXECUTABLE")
        .env("ANTIGRAVITY_APP_DATA_DIR", agy_app_data);
    let json_out = json_cmd.output().unwrap();
    assert!(
        json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&json_out.stderr)
    );

    let mut compact_cmd = Command::new(CREWMOOR);
    compact_cmd
        .args(["team", "status", dir_str, "--compact"])
        .env_remove("TOOL_RULE_HOOK_EXECUTABLE")
        .env("ANTIGRAVITY_APP_DATA_DIR", agy_app_data);
    let compact_out = compact_cmd.output().unwrap();
    assert!(
        compact_out.status.success(),
        "{}",
        String::from_utf8_lossy(&compact_out.stderr)
    );
    (
        serde_json::from_slice(&json_out.stdout).unwrap(),
        String::from_utf8(compact_out.stdout).unwrap(),
    )
}
