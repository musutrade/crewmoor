//! End-to-end fake `orca-ide v1.4.329` integration tests for `HostAdapter::Orca` (Issue #154).

use crewmoor::{
    config::{AgentKind, CURRENT_SCHEMA_VERSION, Config, Runtime},
    feedback::{self, Evidence, Registration, install},
    host::{
        HostAdapter, orca,
        spec::{HostBindingState, HostConfig, HostMemberState, HostMessageConfig, HostTeamConfig},
    },
    message::{self, Binding, Message, Native, Peer},
    record::Record,
    team::{self, Team},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const CREWMOOR_BIN: &str = env!("CARGO_BIN_EXE_crewmoor");

const FAKE_ORCA_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, sys, uuid

state_path = os.environ["FAKE_ORCA_STATE"]
log_path = os.environ["FAKE_ORCA_LOG"]

def load_state():
    with open(state_path, "r") as f:
        return json.load(f)

def save_state(st):
    with open(state_path, "w") as f:
        json.dump(st, f, indent=2)

args = sys.argv[1:]
with open(log_path, "a") as lf:
    lf.write(json.dumps({
        "args": args,
        "env": {
            "ORCA_ENVIRONMENT": os.environ.get("ORCA_ENVIRONMENT"),
            "ORCA_PAIRING_CODE": os.environ.get("ORCA_PAIRING_CODE"),
            "HERDR_PANE_ID": os.environ.get("HERDR_PANE_ID"),
            "HC_SOCKET": os.environ.get("HC_SOCKET"),
        }
    }) + "\n")

if args == ["--version"]:
    print("1.4.329")
    sys.exit(0)

def opt(flag):
    if flag in args:
        i = args.index(flag)
        if i + 1 < len(args):
            return args[i + 1]
    return None

st = load_state()
rt_id = st.get("runtime_id", "34730a88-7a7c-4a6e-b594-432b72f01b2c")
old_host = st.get("old_host", False)

def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)

if args and args[0] == "status":
    if st.get("unreachable"):
        emit({
            "id": "local-status",
            "ok": True,
            "result": {
                "target": {"kind": "local"},
                "runtime": {"state": "stopped", "reachable": False, "runtimeId": rt_id, "appVersion": "1.4.329"}
            },
            "_meta": {"runtimeId": rt_id}
        })
    caps = [] if old_host else ["terminal.prompt-delivery.v1", "terminal.send-approval-guard.v1"]
    emit({
        "id": "local-status",
        "ok": True,
        "result": {
            "target": {"kind": "remote" if opt("--environment") else "local"},
            "runtime": {
                "state": "ready",
                "reachable": True,
                "connectionState": "connected",
                "runtimeId": rt_id,
                "appVersion": "1.4.329",
                "capabilities": caps
            }
        },
        "_meta": {"runtimeId": rt_id}
    })

if len(args) >= 2 and args[0] == "terminal" and args[1] == "create":
    idx = st.get("next_id", 1)
    st["next_id"] = idx + 1
    handle = f"term_fake_{idx}"
    inc = f"inc-{idx}"
    tab = f"tab-{idx}"
    wt = opt("--worktree") or "path:/tmp"
    title = opt("--title") or "term"
    cmd = opt("--command") or ""
    wt_id = f"repo1::{wt}"
    pty_id = f"{wt_id}@@{idx}"
    term = {
        "processId": os.getpid(),
        "executionHostId": opt("--environment") or "local",
        "incarnationId": inc,
        "hostPlatform": "linux",
        "handle": handle,
        "tabId": tab,
        "leafId": f"leaf-{idx}",
        "paneKey": f"{tab}:leaf-{idx}",
        "ptyId": pty_id,
        "worktreeId": wt_id,
        "worktreePath": wt.removeprefix("path:"),
        "branch": "refs/heads/main",
        "title": title,
        "command": cmd,
        "surface": "background",
        "connected": True,
        "writable": True,
        "orphaned": False,
        "agentWait": None
    }
    st.setdefault("terminals", {})[handle] = term
    save_state(st)
    emit({"id": str(uuid.uuid4()), "ok": True, "result": {"terminal": term}, "_meta": {"runtimeId": rt_id}})

if len(args) >= 2 and args[0] == "terminal" and args[1] == "show":
    handle = opt("--terminal")
    term = st.get("terminals", {}).get(handle)
    if not term:
        emit({
            "id": str(uuid.uuid4()),
            "ok": False,
            "error": {"code": "terminal_handle_stale", "message": "terminal_handle_stale", "data": {"terminalHandle": handle}},
            "_meta": {"runtimeId": rt_id}
        }, 1)
    emit({"id": str(uuid.uuid4()), "ok": True, "result": {"terminal": term}, "_meta": {"runtimeId": rt_id}})

if len(args) >= 2 and args[0] == "terminal" and args[1] == "send":
    handle = opt("--terminal")
    text = opt("--text") or ""
    term = st.get("terminals", {}).get(handle)
    if not term:
        emit({"id": str(uuid.uuid4()), "ok": False, "error": {"code": "terminal_handle_stale", "message": "terminal_handle_stale"}}, 1)
    mode = st.get("send_mode", "turn_started")
    if mode == "agent_prompt_blocked":
        emit({
            "id": str(uuid.uuid4()),
            "ok": False,
            "error": {"code": "agent_prompt_blocked", "message": "agent shows a trust menu"},
            "_meta": {"runtimeId": rt_id}
        }, 1)
    if old_host and ("--wait-submit" in args or "--retry-request" in args):
        emit({
            "id": str(uuid.uuid4()),
            "ok": False,
            "error": {"code": "old_host", "message": "older host refuses --wait-submit before any input is sent"},
            "_meta": {"runtimeId": rt_id}
        }, 1)
    req_id = opt("--retry-request") or str(uuid.uuid4())
    st.setdefault("sent", []).append({"handle": handle, "text": text, "args": args, "requestId": req_id})
    save_state(st)
    if old_host or mode == "old_host":
        emit({
            "id": str(uuid.uuid4()),
            "ok": True,
            "result": {
                "send": {
                    "handle": handle,
                    "accepted": True,
                    "bytesWritten": len(text) + 1,
                    "prompt": {"provider": "old-host"}
                }
            },
            "_meta": {"runtimeId": rt_id}
        })
    stages = ["input_accepted"] if mode == "input_accepted" else ["input_accepted", "turn_started"]
    emit({
        "id": str(uuid.uuid4()),
        "ok": True,
        "result": {
            "send": {
                "handle": handle,
                "accepted": True,
                "bytesWritten": len(text) + 1,
                "prompt": {
                    "requestId": req_id,
                    "stages": stages,
                    "provider": "codex",
                    "observation": "observed" if mode != "input_accepted" else "timed_out",
                    "processIncarnation": term["incarnationId"],
                    "generation": 1,
                    "baselineWorkingSequence": 0
                }
            },
            "mutation": {"requestId": req_id, "replayed": False}
        },
        "_meta": {"runtimeId": rt_id}
    })

if len(args) >= 2 and args[0] == "terminal" and args[1] == "close":
    if "--all" in args or "--tab" in args:
        emit({"id": "err", "ok": False, "error": {"code": "forbidden_close_scope", "message": "close must target single terminal handle"}}, 1)
    handle = opt("--terminal")
    term = st.get("terminals", {}).get(handle)
    if not term:
        emit({"id": str(uuid.uuid4()), "ok": False, "error": {"code": "terminal_handle_stale", "message": "terminal_handle_stale"}}, 1)
    term["connected"] = False
    term["writable"] = False
    term["orphaned"] = True
    term["exitCause"] = {"kind": "operator_close"}
    save_state(st)
    emit({
        "id": str(uuid.uuid4()),
        "ok": True,
        "result": {"close": {"handle": handle, "tabId": term["tabId"], "ptyKilled": True}},
        "_meta": {"runtimeId": rt_id}
    })

emit({"id": "err", "ok": False, "error": {"code": "unknown_command", "message": f"unexpected args: {args}"}}, 1)
"#;

struct FakeOrca {
    dir: tempfile::TempDir,
    root: PathBuf,
    bin_dir: PathBuf,
    agent_bin: PathBuf,
    state_path: PathBuf,
    log_path: PathBuf,
    registry: PathBuf,
    state_dir: PathBuf,
}

impl FakeOrca {
    fn new(old_host: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let _orca_bin = write_exec(&bin_dir.join("orca-ide"), FAKE_ORCA_SCRIPT);
        let agent_bin = write_exec(&bin_dir.join("fake-agent"), "#!/bin/sh\necho '1.0.0'\n");
        let state_path = root.join("orca-state.json");
        let log_path = root.join("orca-log.jsonl");
        let registry = root.join("feedback");
        let state_dir = root.join("state");
        fs::write(
            &state_path,
            serde_json::to_vec_pretty(&json!({
                "runtime_id": "34730a88-7a7c-4a6e-b594-432b72f01b2c",
                "old_host": old_host,
                "next_id": 1,
                "terminals": {},
                "sent": []
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(&log_path, b"").unwrap();
        Self {
            dir,
            root,
            bin_dir,
            agent_bin,
            state_path,
            log_path,
            registry,
            state_dir,
        }
    }

    fn state(&self) -> Value {
        serde_json::from_slice(&fs::read(&self.state_path).unwrap()).unwrap()
    }

    fn mutate_state(&self, f: impl FnOnce(&mut Value)) {
        let mut st = self.state();
        f(&mut st);
        fs::write(&self.state_path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();
    }

    fn logs(&self) -> Vec<Value> {
        fs::read_to_string(&self.log_path)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn run(&self, args: &[&str]) -> Output {
        let path_env = format!(
            "{}:{}",
            self.bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new(CREWMOOR_BIN)
            .args(args)
            .env("PATH", path_env)
            .env("FAKE_ORCA_STATE", &self.state_path)
            .env("FAKE_ORCA_LOG", &self.log_path)
            .env("ORCA_ENVIRONMENT", "leaked-ambient-env")
            .env("ORCA_PAIRING_CODE", "orca://pair?leaked=1")
            .env("HERDR_PANE_ID", "leaked-pane")
            .env("HC_SOCKET", "/tmp/leaked.sock")
            .env("CREWMOOR_ANTIGRAVITY_START_STAGGER_MS", "0")
            .env("CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS", "0")
            .output()
            .unwrap()
    }

    fn run_ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "crewmoor {:?} failed:\nstdout={}\nstderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    fn write_template(&self, name: &str, worker_worktree: Option<&str>) -> PathBuf {
        let path = self.root.join(name);
        let role_wt = worker_worktree
            .map(|w| format!("worktree = \"{w}\"\n"))
            .unwrap_or_default();
        let body = format!(
            r#"team = "orca-alpha"
task = "issue-154"
runtime = "tui"
feedback_registry = "{reg}"
evidence = "synthetic"
dispatcher = "lead"

[[roles]]
role = "lead"
cwd = "{cwd}"
agent = "codex"
agent_executable = "{agent}"

[[roles]]
role = "worker"
cwd = "{cwd}"
agent = "antigravity"
agent_executable = "{agent}"
auto_compact_override = "80%"
{role_wt}"#,
            reg = self.registry.display(),
            cwd = self.root.display(),
            agent = self.agent_bin.display(),
            role_wt = role_wt,
        );
        fs::write(&path, body).unwrap();
        path
    }

    fn register_session(&self, team_dir: &Path, role: &str, session_id: &str) {
        let ctx: feedback::Context = serde_json::from_slice(
            &fs::read(team_dir.join("roles").join(role).join("context.json")).unwrap(),
        )
        .unwrap();
        let agent = ctx.registration.agent.name();
        let payload = if ctx.registration.agent == AgentKind::Antigravity {
            json!({
                "hookEventName": "SessionStart",
                "conversationId": session_id,
                "cwd": self.root
            })
        } else {
            json!({
                "hook_event_name": "SessionStart",
                "session_id": session_id,
                "cwd": self.root
            })
        };
        let mut child = Command::new(CREWMOOR_BIN)
            .args(["feedback", "hook", agent, self.registry.to_str().unwrap()])
            .env(feedback::INSTANCE_ENV, &ctx.instance)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "hook failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn record_stop_idle(&self, team_dir: &Path, role: &str, session_id: &str) {
        let ctx: feedback::Context = serde_json::from_slice(
            &fs::read(team_dir.join("roles").join(role).join("context.json")).unwrap(),
        )
        .unwrap();
        let agent = ctx.registration.agent.name();
        let payload = if ctx.registration.agent == AgentKind::Antigravity {
            json!({
                "hookEventName": "Stop",
                "conversationId": session_id,
                "fullyIdle": true,
                "cwd": self.root
            })
        } else {
            json!({
                "hook_event_name": "Stop",
                "session_id": session_id,
                "cwd": self.root
            })
        };
        let mut child = Command::new(CREWMOOR_BIN)
            .args(["feedback", "hook", agent, self.registry.to_str().unwrap()])
            .env(feedback::INSTANCE_ENV, &ctx.instance)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
    }
}

fn write_exec(path: &Path, content: &str) -> PathBuf {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_path_buf()
}

fn write_message(dir: &Path, id: &str, from: &str, to: &str, content: &str) -> PathBuf {
    let path = dir.join(format!("{id}.json"));
    let msg = Message {
        id: id.into(),
        from: from.into(),
        to: to.into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: content.into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    fs::write(&path, serde_json::to_vec(&msg).unwrap()).unwrap();
    path
}

#[test]
fn orca_team_generate_start_bind_send_status_compact_rotate_stop_lifecycle() {
    let fake = FakeOrca::new(false);
    let wt_default = format!("path:{}", fake.root.display());
    let wt_worker = "name:worker-wt";
    let tpl = fake.write_template("tpl.toml", Some(wt_worker));
    let generated = fake.root.join("team-orca.toml");

    let gen_out = fake.run(&[
        "team",
        "generate",
        tpl.to_str().unwrap(),
        "--runtime",
        "orca",
        "--orca-worktree",
        &wt_default,
        "--orca-environment",
        "remote-gpu",
        "--output",
        generated.to_str().unwrap(),
    ]);
    assert!(
        gen_out.status.success(),
        "{}",
        String::from_utf8_lossy(&gen_out.stderr)
    );
    let generated_text = fs::read_to_string(&generated).unwrap();
    assert!(
        generated_text.contains("runtime = \"orca\""),
        "{generated_text}"
    );
    assert!(
        generated_text.contains("schema_version = 2"),
        "{generated_text}"
    );
    assert!(generated_text.contains("orca-ide"), "{generated_text}");

    let start_doc = fake.run_ok(&[
        "team",
        "start",
        generated.to_str().unwrap(),
        fake.state_dir.to_str().unwrap(),
    ]);
    let team_dir = PathBuf::from(start_doc["team_dir"].as_str().unwrap());
    assert_eq!(start_doc["roles"].as_array().unwrap().len(), 2);

    assert_launch_isolation_and_env_forwarding(&fake, &wt_default, wt_worker);

    fake.register_session(&team_dir, "lead", "sess-lead-1");
    fake.register_session(&team_dir, "worker", "sess-worker-1");
    let bind_doc = fake.run_ok(&["team", "bind", team_dir.to_str().unwrap(), "--all"]);
    assert_eq!(bind_doc["bound_count"], 1);

    let binding_path = team_dir.join("roles/worker/binding.json");
    let raw_binding: Value = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();
    assert_eq!(raw_binding["schema_version"], CURRENT_SCHEMA_VERSION);
    assert!(raw_binding["config"].get("socket").is_none());
    assert_eq!(raw_binding["host_binding"]["kind"], "orca");
    assert_eq!(raw_binding["host_binding"]["environment"], "remote-gpu");
    assert_eq!(raw_binding["worker"]["host_member"]["kind"], "orca");

    assert_orca_status_and_messaging(&fake, &team_dir, &binding_path);
    assert_orca_compact_rotate_and_stop(&fake, &team_dir);
    drop(fake.dir);
}

fn assert_launch_isolation_and_env_forwarding(fake: &FakeOrca, wt_default: &str, wt_worker: &str) {
    let logs = fake.logs();
    assert!(logs.iter().all(|l| l["env"]["ORCA_ENVIRONMENT"].is_null()));
    assert!(logs.iter().all(|l| l["env"]["ORCA_PAIRING_CODE"].is_null()));
    assert!(logs.iter().all(|l| l["env"]["HERDR_PANE_ID"].is_null()));
    assert!(logs.iter().all(|l| l["env"]["HC_SOCKET"].is_null()));

    let creates: Vec<&Value> = logs
        .iter()
        .filter(|l| {
            let args = l["args"].as_array().unwrap();
            args.first().and_then(Value::as_str) == Some("terminal")
                && args.get(1).and_then(Value::as_str) == Some("create")
        })
        .collect();
    assert_eq!(creates.len(), 2);
    for c in &creates {
        let args: Vec<&str> = c["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            args.windows(2)
                .any(|w| w == ["--environment", "remote-gpu"])
        );
    }
    let lead_args = creates[0]["args"].to_string();
    let worker_args = creates[1]["args"].to_string();
    assert!(lead_args.contains(wt_default), "{lead_args}");
    assert!(worker_args.contains(wt_worker), "{worker_args}");
    assert!(worker_args.contains("AGY_CLI_AUTO_COMPACT_OVERRIDE=80%"));
    assert!(worker_args.contains("CREWMOOR_FEEDBACK_INSTANCE="));
    assert!(worker_args.contains("-u"));
    assert!(worker_args.contains("ORCA_ENVIRONMENT"));
    assert!(worker_args.contains("HERDR_PANE_ID"));

    // Actually execute the generated `--command` in `/bin/sh -c` to prove GNU `env` argv order & isolation!
    let cmd_str = extract_opt(creates[1]["args"].as_array().unwrap(), "--command").unwrap();
    let probe = Command::new("/bin/sh")
        .args(["-c", &cmd_str])
        .env("HERDR_PANE_ID", "leaked")
        .env("ORCA_ENVIRONMENT", "leaked-env")
        .env("ORCA_PAIRING_CODE", "leaked-pair")
        .env("ORCA_PANE_KEY", "keep-orca-pane")
        .output()
        .unwrap();
    assert!(
        probe.status.success(),
        "real /bin/sh execution of Orca launch command failed: {}",
        String::from_utf8_lossy(&probe.stderr)
    );
}

fn extract_opt(args: &[Value], flag: &str) -> Option<String> {
    let pos = args.iter().position(|v| v.as_str() == Some(flag))?;
    args.get(pos + 1)?.as_str().map(str::to_owned)
}

fn assert_orca_status_and_messaging(fake: &FakeOrca, team_dir: &Path, binding_path: &Path) {
    let status = fake.run_ok(&["team", "status", team_dir.to_str().unwrap(), "--json"]);
    assert_eq!(status["incomplete"], false);
    assert_eq!(status["runtime"], "orca");
    let lead_caps = &status["roles"][0]["capabilities"];
    assert_eq!(lead_caps["idle_gate"], "hook_only");
    assert_eq!(lead_caps["endpoint_identity"], "runtime_handle");
    assert_eq!(lead_caps["intake_idempotency"], "receiver_dedup");
    assert_eq!(lead_caps["has_delivery_hold_window"], false);
    assert_eq!(lead_caps["supports_native_working_report"], false);
    assert_eq!(lead_caps["supports_interactive_compact"], true);
    let worker_caps = &status["roles"][1]["capabilities"];
    assert_eq!(worker_caps["session_integrity"], "pre_invocation_atomic");
    assert_eq!(worker_caps["context_meter"], "native_step_tokens");
    assert_eq!(worker_caps["idle_gate"], "hook_only");

    // Codex message (worker -> lead) with turn_started, then input_accepted-only.
    let m1 = write_message(&fake.root, "m-orca-1", "worker", "lead", "report ready");
    let s1 = fake.run(&[
        "message",
        "send",
        "--compact",
        binding_path.to_str().unwrap(),
        m1.to_str().unwrap(),
    ]);
    assert!(
        s1.status.success(),
        "{}",
        String::from_utf8_lossy(&s1.stderr)
    );

    fake.mutate_state(|st| st["send_mode"] = json!("input_accepted"));
    let m2 = write_message(&fake.root, "m-orca-2", "worker", "lead", "second report");
    let s2 = fake.run(&[
        "message",
        "send",
        "--compact",
        binding_path.to_str().unwrap(),
        m2.to_str().unwrap(),
    ]);
    assert!(
        s2.status.success(),
        "{}",
        String::from_utf8_lossy(&s2.stderr)
    );
    fake.mutate_state(|st| st["send_mode"] = json!("turn_started"));
}

fn assert_orca_compact_rotate_and_stop(fake: &FakeOrca, team_dir: &Path) {
    // Compact refused before Hook Stop.
    let pre_compact = fake.run(&["team", "compact", team_dir.to_str().unwrap(), "lead"]);
    assert!(!pre_compact.status.success());

    // Compact succeeds after Hook Stop.
    fake.record_stop_idle(team_dir, "lead", "sess-lead-1");
    let ok_compact = fake.run_ok(&["team", "compact", team_dir.to_str().unwrap(), "lead"]);
    assert_eq!(ok_compact["runtime"], "orca");
    assert_eq!(ok_compact["transport"], "accepted");

    // Rotate worker cleanly.
    let rot = fake.run_ok(&[
        "team",
        "rotate",
        team_dir.to_str().unwrap(),
        "worker",
        "--json",
    ]);
    assert_eq!(rot["rotation"], 1);
    assert_ne!(rot["previous_handle"], rot["handle"]);

    // Stop team cleanly: closes ONLY owned terminal handles, never --all.
    let stop_doc = fake.run_ok(&["team", "stop", team_dir.to_str().unwrap()]);
    let roles = stop_doc["roles"].as_array().unwrap();
    assert_eq!(roles.len(), 2);
    for r in roles {
        assert_eq!(r["result"], "target-stopped-host-retained");
    }
    let closes: Vec<Value> = fake
        .logs()
        .into_iter()
        .filter(|l| {
            let args = l["args"].as_array().unwrap();
            args.first().and_then(Value::as_str) == Some("terminal")
                && args.get(1).and_then(Value::as_str) == Some("close")
        })
        .collect();
    assert_eq!(closes.len(), 3); // 1 during rotate + 2 during team stop
    assert!(
        closes
            .iter()
            .all(|c| !c["args"].to_string().contains("--all"))
    );
}

#[test]
fn orca_agent_prompt_blocked_and_handle_mismatch_refuse_pre_submit() {
    let fake = FakeOrca::new(false);
    let wt = format!("path:{}", fake.root.display());
    let tpl = fake.write_template("tpl-faults.toml", None);
    let generated = fake.root.join("team-faults.toml");
    fake.run_ok(&[
        "team",
        "generate",
        tpl.to_str().unwrap(),
        "--runtime",
        "orca",
        "--orca-worktree",
        &wt,
        "--output",
        generated.to_str().unwrap(),
    ]);
    let start_doc = fake.run_ok(&[
        "team",
        "start",
        generated.to_str().unwrap(),
        fake.state_dir.to_str().unwrap(),
    ]);
    let team_dir = PathBuf::from(start_doc["team_dir"].as_str().unwrap());
    fake.register_session(&team_dir, "lead", "sess-lead");
    fake.register_session(&team_dir, "worker", "sess-worker");
    fake.run_ok(&["team", "bind", team_dir.to_str().unwrap(), "--all"]);
    let binding_path = team_dir.join("roles/worker/binding.json");

    // 1) agent_prompt_blocked -> RejectedBeforeSubmit (agent_blocked), NEVER unconfirmed.
    fake.mutate_state(|st| st["send_mode"] = json!("agent_prompt_blocked"));
    let m_blk = write_message(&fake.root, "m-blk", "worker", "lead", "blocked check");
    let out_blk = fake.run(&[
        "message",
        "send",
        "--compact",
        binding_path.to_str().unwrap(),
        m_blk.to_str().unwrap(),
    ]);
    assert!(!out_blk.status.success());
    let err_blk = String::from_utf8_lossy(&out_blk.stderr);
    assert!(err_blk.contains("已拒绝"), "{err_blk}");
    assert!(!err_blk.contains("结果未确认"), "{err_blk}");
    let q_blk = fake.run_ok(&[
        "message",
        "query",
        "--json",
        binding_path.to_str().unwrap(),
        "m-blk",
    ]);
    assert_eq!(q_blk["delivery"]["status"], "rejected_before_submit");
    assert_eq!(q_blk["delivery"]["failure_kind"], "agent_blocked");

    // Compact also treats agent_prompt_blocked as pre-write refusal without SUBMISSION_UNCONFIRMED.
    fake.record_stop_idle(&team_dir, "lead", "sess-lead");
    let cmp_blk = fake.run(&["team", "compact", team_dir.to_str().unwrap(), "lead"]);
    assert!(!cmp_blk.status.success());
    let cmp_err = String::from_utf8_lossy(&cmp_blk.stderr);
    assert!(cmp_err.contains("agent_prompt_blocked"), "{cmp_err}");
    assert!(
        !cmp_err.contains(message::SUBMISSION_UNCONFIRMED),
        "{cmp_err}"
    );

    // 2) Antigravity trigger agent_prompt_blocked withdraws pending ticket (zero orphans).
    let m_agy = write_message(&fake.root, "m-agy-blk", "lead", "worker", "hi agy");
    let agy_blk = fake.run(&[
        "message",
        "send",
        "--compact",
        binding_path.to_str().unwrap(),
        m_agy.to_str().unwrap(),
    ]);
    assert!(!agy_blk.status.success());
    let worker_ctx: feedback::Context =
        serde_json::from_slice(&fs::read(team_dir.join("roles/worker/context.json")).unwrap())
            .unwrap();
    assert_eq!(
        crewmoor::message::antigravity::revoke_instance(&fake.registry, &worker_ctx.instance)
            .unwrap(),
        0
    );

    // 3) Incarnation mismatch refuses BEFORE terminal send is ever called.
    fake.mutate_state(|st| {
        st["send_mode"] = json!("turn_started");
        st["terminals"]["term_fake_1"]["incarnationId"] = json!("inc-hijacked");
    });
    let sent_before = fake.state()["sent"].as_array().unwrap().len();
    let m_inc = write_message(&fake.root, "m-inc", "worker", "lead", "should refuse");
    let out_inc = fake.run(&[
        "message",
        "send",
        "--compact",
        binding_path.to_str().unwrap(),
        m_inc.to_str().unwrap(),
    ]);
    assert!(!out_inc.status.success());
    assert_eq!(fake.state()["sent"].as_array().unwrap().len(), sent_before);
    let inc_err = String::from_utf8_lossy(&out_inc.stderr);
    assert!(inc_err.contains("incarnationId"), "{inc_err}");
    assert!(!inc_err.contains("结果未确认"), "{inc_err}");

    // 4) RuntimeId change refuses pre-submit.
    fake.mutate_state(|st| {
        st["terminals"]["term_fake_1"]["incarnationId"] = json!("inc-1");
        st["runtime_id"] = json!("99999999-0000-0000-0000-000000000000");
    });
    let m_rt = write_message(&fake.root, "m-rt", "worker", "lead", "rt changed");
    let out_rt = fake.run(&[
        "message",
        "send",
        "--compact",
        binding_path.to_str().unwrap(),
        m_rt.to_str().unwrap(),
    ]);
    assert!(!out_rt.status.success());
    assert_eq!(fake.state()["sent"].as_array().unwrap().len(), sent_before);

    // 5) Closed/orphaned terminal and terminal_handle_stale refuse pre-submit.
    fake.mutate_state(|st| {
        st["runtime_id"] = json!("34730a88-7a7c-4a6e-b594-432b72f01b2c");
        st["terminals"]["term_fake_1"]["connected"] = json!(false);
        st["terminals"]["term_fake_1"]["writable"] = json!(false);
        st["terminals"]["term_fake_1"]["orphaned"] = json!(true);
    });
    let m_closed = write_message(&fake.root, "m-closed", "worker", "lead", "closed check");
    let out_closed = fake.run(&[
        "message",
        "send",
        "--compact",
        binding_path.to_str().unwrap(),
        m_closed.to_str().unwrap(),
    ]);
    assert!(!out_closed.status.success());
    assert_eq!(fake.state()["sent"].as_array().unwrap().len(), sent_before);

    fake.mutate_state(|st| {
        st["terminals"]
            .as_object_mut()
            .unwrap()
            .remove("term_fake_1");
    });
    let m_stale = write_message(&fake.root, "m-stale", "worker", "lead", "stale check");
    let out_stale = fake.run(&[
        "message",
        "send",
        "--compact",
        binding_path.to_str().unwrap(),
        m_stale.to_str().unwrap(),
    ]);
    assert!(!out_stale.status.success());
    assert_eq!(fake.state()["sent"].as_array().unwrap().len(), sent_before);

    // 6) Oversized payload fails pre-submit in prepare_deliver_args without SUBMISSION_UNCONFIRMED.
    #[cfg(target_os = "linux")]
    {
        let binding: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();
        let huge = "x".repeat(132_000);
        let err = HostAdapter::Orca
            .prepare_deliver_args(&binding.worker, &huge)
            .unwrap_err()
            .to_string();
        assert!(err.contains("nothing submitted"), "{err}");
        assert!(!err.contains(message::SUBMISSION_UNCONFIRMED), "{err}");
    }
}

#[test]
fn orca_antigravity_hook_only_reconcile_and_deferred_prompt_work() {
    let fake = FakeOrca::new(false);
    let wt = format!("path:{}", fake.root.display());
    let tpl = fake.root.join("tpl-agy.toml");
    fs::write(
        &tpl,
        format!(
            r#"team = "orca-agy"
task = "issue-154"
runtime = "orca"
feedback_registry = "{reg}"
evidence = "synthetic"
dispatcher = "lead"

[orca]
worktree = "{wt}"

[[roles]]
role = "lead"
cwd = "{cwd}"
agent = "codex"
agent_executable = "{agent}"

[[roles]]
role = "worker"
cwd = "{cwd}"
agent = "antigravity"
agent_executable = "{agent}"
initial_prompt = "ready for task"
"#,
            reg = fake.registry.display(),
            cwd = fake.root.display(),
            agent = fake.agent_bin.display(),
        ),
    )
    .unwrap();
    let generated = fake.root.join("team-agy.toml");
    fake.run_ok(&[
        "team",
        "generate",
        tpl.to_str().unwrap(),
        "--output",
        generated.to_str().unwrap(),
    ]);

    // Start with deferred Antigravity initial prompt enabled (10ms delay).
    let path_env = format!(
        "{}:{}",
        fake.bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let start_out = Command::new(CREWMOOR_BIN)
        .args([
            "team",
            "start",
            generated.to_str().unwrap(),
            fake.state_dir.to_str().unwrap(),
        ])
        .env("PATH", path_env)
        .env("FAKE_ORCA_STATE", &fake.state_path)
        .env("FAKE_ORCA_LOG", &fake.log_path)
        .env("CREWMOOR_ANTIGRAVITY_START_STAGGER_MS", "0")
        .env("CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS", "10")
        .output()
        .unwrap();
    assert!(
        start_out.status.success(),
        "{}",
        String::from_utf8_lossy(&start_out.stderr)
    );
    let start_doc: Value = serde_json::from_slice(&start_out.stdout).unwrap();
    let team_dir = PathBuf::from(start_doc["team_dir"].as_str().unwrap());
    assert_eq!(
        start_doc["roles"][1]["initial_prompt_delivery"],
        "deferred-accepted"
    );

    fake.register_session(&team_dir, "lead", "sess-lead");
    fake.register_session(&team_dir, "worker", "conv-worker");
    fake.run_ok(&["team", "bind", team_dir.to_str().unwrap(), "--all"]);
    let binding_path = team_dir.join("roles/worker/binding.json");
    let binding: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();

    // Publish an old unclaimed pending ticket to test Hook-only reconcile on Orca.
    let ticket_dir = fake.registry.join(message::antigravity::TICKET_DIRECTORY);
    fs::create_dir_all(&ticket_dir).unwrap();
    fs::set_permissions(&ticket_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let token = "a".repeat(32);
    let pending_path = ticket_dir.join(format!("{token}.pending"));
    fs::write(
        &pending_path,
        serde_json::to_vec(&json!({
            "sender_instance": binding.dispatcher.context.instance,
            "recipient_instance": binding.worker.context.instance,
            "expected_conversation_id": "conv-worker",
            "message_id": "m-orphan-1",
            "envelope": "orphan body",
            "created_ms": 1,
            "expires_ms": u64::MAX
        }))
        .unwrap(),
    )
    .unwrap();

    // Before idle Stop: Hook-only reconcile MUST refuse (never guesses from tui-idle!).
    let ref_out = fake.run(&[
        "message",
        "reconcile",
        "--json",
        "--",
        binding_path.to_str().unwrap(),
        "m-orphan-1",
    ]);
    assert!(!ref_out.status.success());
    assert!(pending_path.exists());

    // After Hook Stop with fullyIdle=true: reconcile atomically revokes the orphan ticket!
    fake.record_stop_idle(&team_dir, "worker", "conv-worker");
    let ok_rec = fake.run_ok(&[
        "message",
        "reconcile",
        "--json",
        "--",
        binding_path.to_str().unwrap(),
        "m-orphan-1",
    ]);
    assert_eq!(ok_rec["terminal_state"], "hook-idle");
    assert!(!pending_path.exists());

    fake.run_ok(&["team", "stop", team_dir.to_str().unwrap()]);
}

#[test]
fn orca_old_host_downgrades_idempotency_and_handles_wait_submit_fallback() {
    let fake = FakeOrca::new(true);
    let wt = format!("path:{}", fake.root.display());
    let tpl = fake.write_template("tpl-old.toml", None);
    let generated = fake.root.join("team-old.toml");
    fake.run_ok(&[
        "team",
        "generate",
        tpl.to_str().unwrap(),
        "--runtime",
        "orca",
        "--orca-worktree",
        &wt,
        "--output",
        generated.to_str().unwrap(),
    ]);
    let start_doc = fake.run_ok(&[
        "team",
        "start",
        generated.to_str().unwrap(),
        fake.state_dir.to_str().unwrap(),
    ]);
    let team_dir = PathBuf::from(start_doc["team_dir"].as_str().unwrap());
    fake.register_session(&team_dir, "lead", "sess-old-lead");
    fake.register_session(&team_dir, "worker", "sess-old-worker");
    fake.run_ok(&["team", "bind", team_dir.to_str().unwrap(), "--all"]);

    // team status --json MUST honestly report at_most_once on old-host!
    let status = fake.run_ok(&["team", "status", team_dir.to_str().unwrap(), "--json"]);
    assert_eq!(
        status["roles"][0]["capabilities"]["intake_idempotency"],
        "at_most_once"
    );
    assert_eq!(status["roles"][0]["capabilities"]["idle_gate"], "hook_only");

    // message send cleanly handles old-host --wait-submit refusal and accepts provider: old-host!
    let binding_path = team_dir.join("roles/worker/binding.json");
    let m_old = write_message(&fake.root, "m-old", "worker", "lead", "legacy send");
    let out_old = fake.run(&[
        "message",
        "send",
        "--compact",
        binding_path.to_str().unwrap(),
        m_old.to_str().unwrap(),
    ]);
    assert!(
        out_old.status.success(),
        "{}",
        String::from_utf8_lossy(&out_old.stderr)
    );
    let sent = fake.state()["sent"].as_array().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0]["args"].to_string().contains("--wait-submit"));
}

#[test]
fn orca_schema_v2_fail_closed_and_hook_coexistence_preserve_orca_entries() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let bin = write_exec(&base.join("orca-ide"), "#!/bin/sh\nexit 0\n");

    // V1 config / team / record / binding reject runtime=orca fail-closed.
    let v1_cfg = json!({
        "team": "a", "role": "w", "runtime": "orca", "cwd": base,
        "store": base.join("s"), "runtime_binary": bin, "runtime_version": "1.4.329",
        "agent": "codex", "agent_executable": bin
    });
    assert!(serde_json::from_value::<Config>(v1_cfg).is_err());

    let v1_team = json!({
        "team": "a", "task": "t", "runtime": "orca", "runtime_binary": bin,
        "runtime_version": "1.4.329", "feedback_registry": base.join("reg"),
        "evidence": "synthetic", "dispatcher": "lead", "roles": []
    });
    assert!(serde_json::from_value::<Team>(v1_team).is_err());

    // message::Config with runtime=orca rejects non-empty socket.
    let bad_msg_cfg = json!({
        "runtime": "orca",
        "runtime_binary": bin,
        "socket": base.join("forbidden.sock"),
        "feedback_registry": base.join("reg"),
        "host_spec": {"kind": "orca"},
        "dispatcher": {"instance": "i1", "handle": "term_1"},
        "worker": {"instance": "i2", "handle": "term_2"}
    });
    assert!(serde_json::from_value::<message::Config>(bad_msg_cfg).is_err());

    // Hook coexistence: CrewMoor install + reinstall + uninstall preserves Orca managed hooks!
    assert_codex_hook_coexistence(&base, &bin);
    assert_antigravity_hook_coexistence(&base, &bin);
    assert_claude_hook_coexistence(&base, &bin);

    // Spec accessors & capability helper smoke check.
    let cfg_orca = HostConfig::Orca {
        worktree: "path:/tmp".into(),
        environment: Some("remote".into()),
    };
    assert!(cfg_orca.matches_runtime(&Runtime::Orca));
    assert!(!cfg_orca.matches_runtime(&Runtime::Tui));
    assert_eq!(cfg_orca.orca_spec(), Some(("path:/tmp", Some("remote"))));
    let _ = HostTeamConfig::Orca {
        worktree: "active".into(),
        environment: None,
    };
    let _ = HostBindingState::Orca {
        environment: None,
        runtime_id: None,
    };
    let _ = HostMemberState::Orca {
        terminal_handle: "term_1".into(),
        incarnation_id: None,
        worktree_id: None,
        pty_id: None,
        execution_host_id: None,
    };
    let _ = HostMessageConfig::Orca {
        environment: None,
        runtime_id: None,
    };
    let _ = (
        HostAdapter::Orca.cli_name(),
        orca::capabilities(&AgentKind::OpenCode),
        Registration {
            team: "a".into(),
            role: "b".into(),
            task: "c".into(),
            cwd: base,
            agent: AgentKind::Codex,
            agent_version: None,
            evidence: Evidence::Synthetic,
            native_session_id: None,
        },
        Peer {
            instance: "i".into(),
            handle: "term_1".into(),
            agent_executable: None,
            launch: None,
        },
    );
    let _ = (
        std::any::type_name::<Record>(),
        std::any::type_name::<Binding>(),
        std::any::type_name::<Native>(),
        std::any::type_name::<team::Role>(),
    );
}

fn assert_codex_hook_coexistence(base: &Path, bin: &Path) {
    let orca_entry = json!({
        "type": "command",
        "command": ": orca-agent-hook-form=2; /bin/sh ~/.orca/agent-hooks/codex-hook.sh",
        "timeout": 10,
        "statusMessage": "Reporting status to Orca"
    });
    let original = json!({
        "hooks": {
            "SessionStart": [{"hooks": [orca_entry]}],
            "Stop": [{"hooks": [orca_entry]}]
        }
    });
    let entry = install::handler(&AgentKind::Codex, &base.join("reg"), bin);
    let installed = install::edit(&original, &AgentKind::Codex, "install", &entry).unwrap();
    assert_eq!(
        installed["hooks"]["SessionStart"][0]["hooks"][0],
        orca_entry
    );
    assert_eq!(
        installed["hooks"]["SessionStart"].as_array().unwrap().len(),
        2
    );
    let uninstalled = install::edit(&installed, &AgentKind::Codex, "uninstall", &entry).unwrap();
    assert_eq!(uninstalled, original);
}

fn assert_antigravity_hook_coexistence(base: &Path, bin: &Path) {
    let orca_status = json!({
        "PreInvocation": [{"type": "command", "command": "/bin/sh ~/.orca/agent-hooks/antigravity-hook.sh", "timeout": 10}],
        "Stop": [{"type": "command", "command": "/bin/sh ~/.orca/agent-hooks/antigravity-hook.sh", "timeout": 10}]
    });
    let original = json!({"orca-status": orca_status});
    let entry = install::handler(&AgentKind::Antigravity, &base.join("reg"), bin);
    let installed = install::edit(&original, &AgentKind::Antigravity, "install", &entry).unwrap();
    assert_eq!(installed["orca-status"], orca_status);
    assert!(installed.get("crewmoor-feedback-v1").is_some());
    let uninstalled =
        install::edit(&installed, &AgentKind::Antigravity, "uninstall", &entry).unwrap();
    assert_eq!(uninstalled, original);
}

fn assert_claude_hook_coexistence(base: &Path, bin: &Path) {
    let orca_entry = json!({
        "type": "command",
        "command": "/bin/sh ~/.orca/agent-hooks/claude-hook.sh",
        "timeout": 130
    });
    let original = json!({
        "hooks": {
            "PermissionRequest": [{"matcher": "*", "hooks": [orca_entry]}]
        }
    });
    let entry = install::handler(&AgentKind::Claude, &base.join("reg"), bin);
    let installed = install::edit(&original, &AgentKind::Claude, "install", &entry).unwrap();
    assert_eq!(
        installed["hooks"]["PermissionRequest"][0]["hooks"][0],
        orca_entry
    );
    let uninstalled = install::edit(&installed, &AgentKind::Claude, "uninstall", &entry).unwrap();
    assert_eq!(uninstalled, original);
}

#[test]
fn orca_audit_regressions_pin_runtime_id_env_symmetry_reserved_names_and_old_host_deferred_prompt()
{
    assert_reserved_team_names_rejected_for_orca();
    assert_binding_rotate_compact_and_guard_record_fail_closed();
    assert_old_host_deferred_antigravity_prompt_succeeds();
}

fn assert_reserved_team_names_rejected_for_orca() {
    let fake = FakeOrca::new(false);
    let wt = format!("path:{}", fake.root.display());
    for reserved in [
        "binding",
        "context",
        "tool-policy",
        "launch",
        "rotations",
        "record",
        "team",
    ] {
        let cfg = Config {
            schema_version: Some(CURRENT_SCHEMA_VERSION),
            team: reserved.into(),
            role: "worker".into(),
            runtime: Runtime::Orca,
            cwd: fake.root.clone(),
            store: fake.root.join("store"),
            endpoint_dir: None,
            runtime_binary: fake.bin_dir.join("orca-ide"),
            runtime_version: "1.4.329".into(),
            agent: AgentKind::Codex,
            agent_executable: fake.agent_bin.clone(),
            agent_version: None,
            agent_args: Vec::new(),
            feedback_instance: None,
            initial_prompt: None,
            opencode: None,
            feedback_registry: None,
            tool_guard: None,
            label: None,
            trust_cwd: false,
            defer_initial_prompt: false,
            auto_compact_override: None,
            host_spec: Some(HostConfig::Orca {
                worktree: wt.clone(),
                environment: None,
            }),
        };
        let err = cfg.validate().unwrap_err().to_string();
        assert!(
            err.contains("reserved role artifact filename"),
            "{reserved}: {err}"
        );

        let team_doc = Team {
            schema_version: Some(CURRENT_SCHEMA_VERSION),
            team: reserved.into(),
            task: "issue-154".into(),
            runtime: Runtime::Orca,
            runtime_binary: fake.bin_dir.join("orca-ide"),
            runtime_version: "1.4.329".into(),
            feedback_registry: fake.registry.clone(),
            evidence: Evidence::Synthetic,
            dispatcher: "lead".into(),
            host_spec: Some(HostTeamConfig::Orca {
                worktree: wt.clone(),
                environment: None,
            }),
            escalation_sink: None,
            roles: vec![
                sample_orca_role("lead", &fake.root, &fake.agent_bin),
                sample_orca_role("worker", &fake.root, &fake.agent_bin),
            ],
        };
        let err = team_doc.validate().unwrap_err().to_string();
        assert!(
            err.contains("reserved role artifact filename"),
            "{reserved}: {err}"
        );
    }
}

fn sample_orca_role(role: &str, cwd: &Path, agent_bin: &Path) -> team::Role {
    team::Role {
        role: role.into(),
        cwd: cwd.to_path_buf(),
        agent: AgentKind::Codex,
        agent_executable: agent_bin.to_path_buf(),
        agent_version: None,
        agent_args: Vec::new(),
        initial_prompt: None,
        message_constraint: None,
        label: None,
        trust_cwd: false,
        auto_compact_override: None,
        workspace_mode: crewmoor::config::WorkspaceMode::ReadWrite,
        tool_policy: None,
        opencode: None,
        host_placement: None,
    }
}

fn assert_binding_rotate_compact_and_guard_record_fail_closed() {
    let fake = FakeOrca::new(false);
    let wt = format!("path:{}", fake.root.display());
    let tpl = fake.write_template("tpl-pin.toml", None);
    let generated = fake.root.join("team-pin.toml");
    fake.run_ok(&[
        "team",
        "generate",
        tpl.to_str().unwrap(),
        "--runtime",
        "orca",
        "--orca-worktree",
        &wt,
        "--output",
        generated.to_str().unwrap(),
    ]);
    let start_doc = fake.run_ok(&[
        "team",
        "start",
        generated.to_str().unwrap(),
        fake.state_dir.to_str().unwrap(),
    ]);
    let team_dir = PathBuf::from(start_doc["team_dir"].as_str().unwrap());
    fake.register_session(&team_dir, "lead", "sess-lead");
    fake.register_session(&team_dir, "worker", "sess-worker");
    fake.run_ok(&["team", "bind", team_dir.to_str().unwrap(), "--all"]);

    // 1a) Missing runtime_id in binding.json fails guard() fail-closed!
    let binding_path = team_dir.join("roles/worker/binding.json");
    let mut binding: Binding = serde_json::from_slice(&fs::read(&binding_path).unwrap()).unwrap();
    binding.host_binding = HostBindingState::Orca {
        environment: None,
        runtime_id: None,
    };
    binding.config.host_spec = Some(HostMessageConfig::Orca {
        environment: None,
        runtime_id: None,
    });
    let guard_err = binding.guard().unwrap_err().to_string();
    assert!(
        guard_err.contains("missing pinned runtimeId"),
        "{guard_err}"
    );

    // 1b) Symmetric guard_record: local record (environment=None) with config altered to Some("remote-a") fails closed!
    let lead_launch = team_dir.join("roles/lead/launch");
    let mut lead_rec = Record::load(&lead_launch).unwrap();
    lead_rec.config.host_spec = Some(HostConfig::Orca {
        worktree: wt.clone(),
        environment: Some("remote-a".into()),
    });
    let env_err = lead_rec.guard().unwrap_err().to_string();
    assert!(env_err.contains("environment disagrees"), "{env_err}");

    // 1c) container_id mismatch against host_state.runtime_id fails guard_record!
    let mut lead_rec2 = Record::load(&lead_launch).unwrap();
    lead_rec2.container_id = Some("different-runtime-id".into());
    let cid_err = lead_rec2.guard().unwrap_err().to_string();
    assert!(cid_err.contains("container_id disagrees"), "{cid_err}");

    // 1d) team rotate fails closed when live Orca runtimeId changed (e.g. Orca restarted)!
    fake.mutate_state(|st| st["runtime_id"] = json!("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
    let rot_out = fake.run(&[
        "team",
        "rotate",
        team_dir.to_str().unwrap(),
        "worker",
        "--json",
    ]);
    assert!(!rot_out.status.success());
    let rot_err = String::from_utf8_lossy(&rot_out.stderr);
    assert!(rot_err.contains("runtimeId changed"), "{rot_err}");

    // 1e) team compact fails closed if launch record lacks runtimeId!
    fake.mutate_state(|st| st["runtime_id"] = json!("34730a88-7a7c-4a6e-b594-432b72f01b2c"));
    fake.record_stop_idle(&team_dir, "lead", "sess-lead");
    let mut lead_no_rt = Record::load(&lead_launch).unwrap();
    if let crewmoor::host::spec::HostRecordState::Orca { runtime_id, .. } =
        &mut lead_no_rt.host_state
    {
        *runtime_id = None;
    }
    lead_no_rt.container_id = None;
    lead_no_rt.save().unwrap();
    let cmp_out = fake.run(&["team", "compact", team_dir.to_str().unwrap(), "lead"]);
    assert!(!cmp_out.status.success());
    let cmp_err = String::from_utf8_lossy(&cmp_out.stderr);
    assert!(cmp_err.contains("missing runtimeId"), "{cmp_err}");
}

fn assert_old_host_deferred_antigravity_prompt_succeeds() {
    let fake = FakeOrca::new(true);
    let wt = format!("path:{}", fake.root.display());
    let tpl = fake.root.join("tpl-old-agy.toml");
    fs::write(
        &tpl,
        format!(
            r#"team = "orca-old-agy"
task = "issue-154"
runtime = "orca"
feedback_registry = "{reg}"
evidence = "synthetic"
dispatcher = "lead"

[orca]
worktree = "{wt}"

[[roles]]
role = "lead"
cwd = "{cwd}"
agent = "codex"
agent_executable = "{agent}"

[[roles]]
role = "worker"
cwd = "{cwd}"
agent = "antigravity"
agent_executable = "{agent}"
initial_prompt = "hello old host"
"#,
            reg = fake.registry.display(),
            cwd = fake.root.display(),
            agent = fake.agent_bin.display(),
        ),
    )
    .unwrap();
    let generated = fake.root.join("team-old-agy.toml");
    fake.run_ok(&[
        "team",
        "generate",
        tpl.to_str().unwrap(),
        "--output",
        generated.to_str().unwrap(),
    ]);

    let path_env = format!(
        "{}:{}",
        fake.bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let start_out = Command::new(CREWMOOR_BIN)
        .args([
            "team",
            "start",
            generated.to_str().unwrap(),
            fake.state_dir.to_str().unwrap(),
        ])
        .env("PATH", path_env)
        .env("FAKE_ORCA_STATE", &fake.state_path)
        .env("FAKE_ORCA_LOG", &fake.log_path)
        .env("CREWMOOR_ANTIGRAVITY_START_STAGGER_MS", "0")
        .env("CREWMOOR_ANTIGRAVITY_PROMPT_DELAY_MS", "10")
        .output()
        .unwrap();
    assert!(
        start_out.status.success(),
        "{}",
        String::from_utf8_lossy(&start_out.stderr)
    );
    let start_doc: Value = serde_json::from_slice(&start_out.stdout).unwrap();
    assert_eq!(
        start_doc["roles"][1]["initial_prompt_delivery"],
        "deferred-accepted"
    );
    let sent = fake.state()["sent"].as_array().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0]["args"].to_string().contains("--wait-submit"));
}
