//! End-to-end integration tests for Phase 4 (#156, closing #75 & #146):
//! 1. Same-machine heterogeneous bidirectional handoff (`Herdr` <-> `Orca` via `file://`)
//! 2. Cross-machine bidirectional handoff (`Herdr` <-> `Orca` via `ssh:// ... crewmoor receive`)
//! 3. Same role name on two distinct Hosts (`host-a/worker` vs `host-b/worker`) without collision
//! 4. Fail-closed authorization, binding, integrity digest, and HMAC checks before touching target
//! 5. Target session replaced (refused before submit), disconnect/timeout (`unconfirmed`, no retry),
//!    and late reply strictly attributed to original `message_id` + old session
//! 6. Receiver `(binding_id, message_id)` idempotency ledger, conflict refusal, and CMRA `0x61`
//!    explicit `crewmoor message resend` gating

use crewmoor::{
    config::{AgentKind, CURRENT_SCHEMA_VERSION, Host, Runtime, WorkspaceMode},
    decisions::capability_matrix::{EndpointIdentity, IntakeIdempotency},
    escalation::{self, EscalationKind},
    feedback::{self, Evidence, Registration},
    host::spec::{HostBindingState, HostMemberState, HostMessageConfig, HostTeamConfig},
    message::{self, Binding, Config as MsgConfig, Message, Peer},
    remote::{
        AuthorizedPeer, CREWMOOR_SSH_BIN_ENV, EndpointUri, LogicalAddress, ReceivePolicy,
        ReceiveReceipt, ReceiveStatus, RemoteIntakeRequest, RemoteLocalSide, RemotePeerBinding,
        RemoteTransport, compute_intake_mac, handle_intake_path, remote_capabilities,
    },
    team::{Role, Team},
    trace,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs,
    os::unix::{fs::MetadataExt, fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::Duration,
};

const CREWMOOR_BIN: &str = env!("CARGO_BIN_EXE_crewmoor");

fn make_exec(path: &Path, body: &str) -> PathBuf {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_path_buf()
}

fn run_cli(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(CREWMOOR_BIN);
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn run_cli_stdin(args: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(CREWMOOR_BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(stdin_bytes).unwrap();
    child.wait_with_output().unwrap()
}

fn tree_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    collect_tree(root, root, &mut out);
    out
}

fn collect_tree(root: &Path, cur: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(cur).unwrap() {
        let p = entry.unwrap().path();
        let meta = fs::symlink_metadata(&p).unwrap();
        let rel = p.strip_prefix(root).unwrap().display().to_string();
        if meta.is_dir() {
            out.insert(format!("{rel}/"), Vec::new());
            collect_tree(root, &p, out);
        } else if meta.is_file() {
            out.insert(rel, fs::read(&p).unwrap());
        }
    }
}

fn make_mock_herdr(path: &Path, prompt_log: &Path, pane: &str, session: &str) -> PathBuf {
    let body = format!(
        r#"#!/usr/bin/env python3
import json, sys
args = [a for a in sys.argv[1:] if a != "--json"]
# Strip leading --socket <sock>
if len(args) >= 2 and args[0] == "--socket":
    args = args[2:]
agent_obj = {{
    "agent": "codex",
    "pane_id": "{pane}",
    "terminal_id": "term-{pane}",
    "workspace_id": "w1",
    "agent_session": {{"kind": "id", "value": "{session}"}}
}}
if args[:2] == ["agent", "get"]:
    print(json.dumps({{"agent": agent_obj}}))
elif args[:2] == ["agent", "prompt"]:
    with open("{log}", "a", encoding="utf-8") as fh:
        fh.write(args[-1] + "\n---\n")
    print(json.dumps({{"type": "agent_prompted", "agent": agent_obj}}))
else:
    sys.stderr.write(f"unexpected herdr args: {{args}}\n")
    sys.exit(1)
"#,
        log = prompt_log.display()
    );
    make_exec(path, &body)
}

fn make_mock_orca(path: &Path, prompt_log: &Path, handle: &str, incarnation: &str) -> PathBuf {
    let body = format!(
        r#"#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
if args and args[0] == "status":
    print(json.dumps({{
        "ok": True,
        "_meta": {{"runtimeId": "rt-orca-b"}},
        "result": {{
            "runtime": {{
                "reachable": True,
                "state": "ready",
                "runtimeId": "rt-orca-b",
                "appVersion": "1.4.329",
                "capabilities": ["terminal.prompt-delivery.v1"]
            }}
        }}
    }}))
elif args[:2] == ["terminal", "show"]:
    print(json.dumps({{
        "ok": True,
        "_meta": {{"runtimeId": "rt-orca-b"}},
        "result": {{
            "terminal": {{
                "handle": "{handle}",
                "connected": True,
                "orphaned": False,
                "writable": True,
                "incarnationId": "{incarnation}",
                "worktreeId": "wt-b",
                "ptyId": "pty-b",
                "executionHostId": "host-b"
            }}
        }}
    }}))
elif args[:2] == ["terminal", "send"]:
    text = args[args.index("--text") + 1]
    with open("{log}", "a", encoding="utf-8") as fh:
        fh.write(text + "\n---\n")
    print(json.dumps({{
        "ok": True,
        "meta": {{"runtimeId": "rt-orca-b"}},
        "result": {{
            "send": {{
                "handle": "{handle}",
                "accepted": True,
                "submitted": True,
                "requestId": "11111111-2222-4333-8444-555555555555",
                "provider": "orca-host"
            }}
        }}
    }}))
else:
    sys.stderr.write(f"unexpected orca args: {{args}}\n")
    sys.exit(1)
"#,
        log = prompt_log.display()
    );
    make_exec(path, &body)
}

fn make_ssh_bridge(path: &Path, argv_log: &Path, mode: &str) -> PathBuf {
    let body = format!(
        r#"#!/usr/bin/env python3
import json, shlex, subprocess, sys, time
args = sys.argv[1:]
with open("{log}", "a", encoding="utf-8") as fh:
    fh.write(json.dumps(args) + "\n")
mode = "{mode}"
if mode == "hang":
    subprocess.Popen(["sleep", "30"])
    time.sleep(30)
    sys.exit(0)
if "--" not in args:
    sys.stderr.write("missing -- separator\n")
    sys.exit(255)
sep = args.index("--")
dest = args[sep + 1]
remote_cmd = args[sep + 2]
if dest.startswith("-"):
    sys.stderr.write("option injection in dest\n")
    sys.exit(255)
stdin_data = sys.stdin.buffer.read()
if mode == "drop_after_delivery":
    cmd_parts = shlex.split(remote_cmd)
    subprocess.run(cmd_parts, input=stdin_data, capture_output=True)
    sys.stderr.write("Connection to host-b closed by remote host.\n")
    sys.exit(255)
cmd_parts = shlex.split(remote_cmd)
proc = subprocess.run(cmd_parts, input=stdin_data, capture_output=True)
sys.stdout.buffer.write(proc.stdout)
sys.stderr.buffer.write(proc.stderr)
sys.exit(proc.returncode)
"#,
        log = argv_log.display()
    );
    make_exec(path, &body)
}

fn register_peer(
    reg: &Path,
    cwd: &Path,
    team: &str,
    role: &str,
    session: &str,
) -> feedback::Context {
    feedback::register(
        reg,
        Registration {
            team: team.into(),
            role: role.into(),
            task: "issue-156".into(),
            cwd: cwd.to_path_buf(),
            agent: AgentKind::Codex,
            agent_version: None,
            evidence: Evidence::Synthetic,
            native_session_id: Some(session.into()),
        },
    )
    .unwrap()
}

fn make_role(name: &str, cwd: &Path, bin: &Path) -> Role {
    Role {
        role: name.into(),
        cwd: cwd.to_path_buf(),
        agent: AgentKind::Codex,
        agent_executable: bin.to_path_buf(),
        agent_version: None,
        agent_args: Vec::new(),
        initial_prompt: None,
        message_constraint: None,
        label: None,
        trust_cwd: false,
        auto_compact_override: None,
        workspace_mode: WorkspaceMode::ReadWrite,
        tool_policy: None,
        opencode: None,
        host_placement: None,
    }
}

fn write_team_json(
    team_dir: &Path,
    runtime: Runtime,
    bin: &Path,
    sock: Option<&Path>,
    reg: &Path,
    dispatcher: &str,
    roles: Vec<Role>,
) {
    fs::create_dir_all(team_dir.join("roles")).unwrap();
    let host_spec = match runtime {
        Runtime::Tui => Some(HostTeamConfig::HerdrTui {
            host: Some(Host {
                socket: sock.unwrap().to_path_buf(),
                server_version: "0.9.5".into(),
                workspace_id: None,
            }),
            workspace_label: None,
        }),
        Runtime::Orca => Some(HostTeamConfig::Orca {
            worktree: format!("path:{}", team_dir.display()),
            environment: None,
        }),
        Runtime::Core => Some(HostTeamConfig::HerdrCore { app_target: None }),
    };
    let team = Team {
        schema_version: Some(CURRENT_SCHEMA_VERSION),
        team: "xteam".into(),
        task: "issue-156".into(),
        runtime,
        runtime_binary: bin.to_path_buf(),
        runtime_version: "1.4.329".into(),
        feedback_registry: reg.to_path_buf(),
        evidence: Evidence::Synthetic,
        dispatcher: dispatcher.into(),
        host_spec,
        escalation_sink: None,
        roles,
    };
    fs::write(
        team_dir.join("team.json"),
        serde_json::to_vec_pretty(&team).unwrap(),
    )
    .unwrap();
}

struct HerdrRemoteBindingSpec<'a> {
    team_dir: &'a Path,
    team_name: &'a str,
    bin: &'a Path,
    sock: &'a Path,
    reg: &'a Path,
    local_ctx: feedback::Context,
    remote_ctx: feedback::Context,
    pane: &'a str,
    local_session: &'a str,
    remote: RemotePeerBinding,
}

fn write_herdr_remote_binding(spec: HerdrRemoteBindingSpec<'_>) -> (PathBuf, Binding) {
    let meta = fs::metadata(spec.sock).unwrap();
    let role_dir = spec
        .team_dir
        .join("roles")
        .join(&spec.local_ctx.registration.role);
    fs::create_dir_all(&role_dir).unwrap();
    fs::write(
        role_dir.join("context.json"),
        serde_json::to_vec_pretty(&spec.local_ctx).unwrap(),
    )
    .unwrap();
    let path = role_dir.join("binding.json");
    let binding = Binding {
        schema_version: Some(CURRENT_SCHEMA_VERSION),
        team: spec.team_name.into(),
        host_binding: HostBindingState::HerdrTui {
            socket_device: meta.dev(),
            socket_inode: meta.ino(),
        },
        config: MsgConfig {
            runtime: Runtime::Tui,
            runtime_binary: spec.bin.to_path_buf(),
            socket: spec.sock.to_path_buf(),
            feedback_registry: spec.reg.to_path_buf(),
            team_config: Some(spec.team_dir.join("team.json")),
            worker_constraint: None,
            host_spec: Some(HostMessageConfig::HerdrTui {}),
            dispatcher: Peer {
                instance: spec.local_ctx.instance.clone(),
                handle: spec.pane.into(),
                agent_executable: None,
                launch: None,
            },
            worker: Peer {
                instance: spec.remote_ctx.instance.clone(),
                handle: "remote-peer".into(),
                agent_executable: None,
                launch: None,
            },
        },
        dispatcher: message::Member {
            context: spec.local_ctx,
            handle: spec.pane.into(),
            native_session: Some(spec.local_session.into()),
            opencode: None,
            host_member: HostMemberState::HerdrTui {
                terminal_id: Some(format!("term-{}", spec.pane)),
                workspace_id: Some("w1".into()),
                process: None,
            },
        },
        worker: message::Member {
            context: spec.remote_ctx,
            handle: "remote-peer".into(),
            native_session: spec.remote.remote_address.session_ref.clone(),
            opencode: None,
            host_member: HostMemberState::HerdrTui {
                terminal_id: None,
                workspace_id: None,
                process: None,
            },
        },
        remote: Some(spec.remote),
    };
    fs::write(&path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
    (path, binding)
}

struct OrcaRemoteBindingSpec<'a> {
    team_dir: &'a Path,
    team_name: &'a str,
    bin: &'a Path,
    reg: &'a Path,
    local_ctx: feedback::Context,
    remote_ctx: feedback::Context,
    handle: &'a str,
    local_session: &'a str,
    incarnation: &'a str,
    remote: RemotePeerBinding,
}

fn write_orca_remote_binding(spec: OrcaRemoteBindingSpec<'_>) -> (PathBuf, Binding) {
    let role_dir = spec
        .team_dir
        .join("roles")
        .join(&spec.local_ctx.registration.role);
    fs::create_dir_all(&role_dir).unwrap();
    fs::write(
        role_dir.join("context.json"),
        serde_json::to_vec_pretty(&spec.local_ctx).unwrap(),
    )
    .unwrap();
    let path = role_dir.join("binding.json");
    let binding = Binding {
        schema_version: Some(CURRENT_SCHEMA_VERSION),
        team: spec.team_name.into(),
        host_binding: HostBindingState::Orca {
            environment: None,
            runtime_id: Some("rt-orca-b".into()),
        },
        config: MsgConfig {
            runtime: Runtime::Orca,
            runtime_binary: spec.bin.to_path_buf(),
            socket: PathBuf::new(),
            feedback_registry: spec.reg.to_path_buf(),
            team_config: Some(spec.team_dir.join("team.json")),
            worker_constraint: None,
            host_spec: Some(HostMessageConfig::Orca {
                environment: None,
                runtime_id: Some("rt-orca-b".into()),
            }),
            dispatcher: Peer {
                instance: spec.local_ctx.instance.clone(),
                handle: spec.handle.into(),
                agent_executable: None,
                launch: None,
            },
            worker: Peer {
                instance: spec.remote_ctx.instance.clone(),
                handle: "remote-peer".into(),
                agent_executable: None,
                launch: None,
            },
        },
        dispatcher: message::Member {
            context: spec.local_ctx,
            handle: spec.handle.into(),
            native_session: Some(spec.local_session.into()),
            opencode: None,
            host_member: HostMemberState::Orca {
                terminal_handle: spec.handle.into(),
                incarnation_id: Some(spec.incarnation.into()),
                worktree_id: Some("wt-b".into()),
                pty_id: Some("pty-b".into()),
                execution_host_id: Some("host-b".into()),
            },
        },
        worker: message::Member {
            context: spec.remote_ctx,
            handle: "remote-peer".into(),
            native_session: spec.remote.remote_address.session_ref.clone(),
            opencode: None,
            host_member: HostMemberState::Orca {
                terminal_handle: "remote-peer".into(),
                incarnation_id: None,
                worktree_id: None,
                pty_id: None,
                execution_host_id: None,
            },
        },
        remote: Some(spec.remote),
    };
    fs::write(&path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
    (path, binding)
}

fn write_receive_policy(path: &Path, host_id: &str, peers: Vec<AuthorizedPeer>) {
    let policy = ReceivePolicy {
        schema_version: CURRENT_SCHEMA_VERSION,
        host_id: host_id.into(),
        peers,
    };
    fs::write(path, serde_json::to_vec_pretty(&policy).unwrap()).unwrap();
}

fn make_business_msg(
    id: &str,
    from: &str,
    to: &str,
    from_host: Option<&str>,
    to_host: Option<&str>,
    reply_to: Option<&str>,
    content: &str,
) -> Message {
    Message {
        id: id.into(),
        from: from.into(),
        to: to.into(),
        from_host: from_host.map(str::to_owned),
        to_host: to_host.map(str::to_owned),
        from_session_ref: None,
        to_session_ref: None,
        reply_to: reply_to.map(str::to_owned),
        content: content.into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    }
}

struct DualHostEnv {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    _sock_a: UnixListener,
    team_a: PathBuf,
    team_b: PathBuf,
    reg_b: PathBuf,
    bind_a_path: PathBuf,
    bind_b_path: PathBuf,
    policy_a_path: PathBuf,
    policy_b_path: PathBuf,
    log_a: PathBuf,
    log_b: PathBuf,
    ctx_b: feedback::Context,
}

fn setup_dual_host(role_a: &str, role_b: &str, use_ssh: bool, secret_file: bool) -> DualHostEnv {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let reg_a = base.join("host-a/reg");
    let reg_b = base.join("host-b/reg");
    let team_a = base.join("host-a/team");
    let team_b = base.join("host-b/team");
    let log_a = base.join("host-a/prompts.log");
    let log_b = base.join("host-b/prompts.log");
    let sock_a_path = base.join("host-a/herdr.sock");
    fs::create_dir_all(sock_a_path.parent().unwrap()).unwrap();
    fs::create_dir_all(base.join("host-b")).unwrap();
    let sock_a = UnixListener::bind(&sock_a_path).unwrap();

    let herdr_bin = make_mock_herdr(&base.join("host-a/herdr"), &log_a, "w1:p-a", "sess-a1");
    let orca_bin = make_mock_orca(&base.join("host-b/orca-ide"), &log_b, "term_b", "inc-b1");
    let agent_bin = make_exec(&base.join("agent-bin"), "#!/bin/sh\nexit 0\n");

    let ctx_a = register_peer(&reg_a, &base, "xteam", role_a, "sess-a1");
    let ctx_b = register_peer(&reg_b, &base, "xteam", role_b, "sess-b1");

    write_team_json(
        &team_a,
        Runtime::Tui,
        &herdr_bin,
        Some(&sock_a_path),
        &reg_a,
        role_a,
        vec![
            make_role(role_a, &base, &agent_bin),
            make_role("aux", &base, &agent_bin),
        ],
    );
    write_team_json(
        &team_b,
        Runtime::Orca,
        &orca_bin,
        None,
        &reg_b,
        role_b,
        vec![
            make_role(role_b, &base, &agent_bin),
            make_role("aux", &base, &agent_bin),
        ],
    );

    let policy_a_path = base.join("host-a/receive.json");
    let policy_b_path = base.join("host-b/receive.json");
    let ep_to_b = make_endpoint(use_ssh, "host-b.example.net", &policy_b_path);
    let ep_to_a = make_endpoint(use_ssh, "host-a.example.net", &policy_a_path);
    let (sec_inline, sec_path) = make_secret_pair(&base, secret_file);

    let remote_a_to_b = RemotePeerBinding {
        binding_id: "pair-ab-1".into(),
        local_side: RemoteLocalSide::Dispatcher,
        endpoint: ep_to_b,
        local_address: LogicalAddress {
            host_id: "host-a".into(),
            role: role_a.into(),
            session_ref: Some("sess-a1".into()),
        },
        remote_address: LogicalAddress {
            host_id: "host-b".into(),
            role: role_b.into(),
            session_ref: Some("sess-b1".into()),
        },
        intake_idempotency: IntakeIdempotency::ReceiverDedup,
        timeout_ms: 10_000,
        auth_secret: sec_inline.clone(),
        auth_secret_file: sec_path.clone(),
    };
    let remote_b_to_a = RemotePeerBinding {
        binding_id: "pair-ab-1".into(),
        local_side: RemoteLocalSide::Dispatcher,
        endpoint: ep_to_a,
        local_address: LogicalAddress {
            host_id: "host-b".into(),
            role: role_b.into(),
            session_ref: Some("sess-b1".into()),
        },
        remote_address: LogicalAddress {
            host_id: "host-a".into(),
            role: role_a.into(),
            session_ref: Some("sess-a1".into()),
        },
        intake_idempotency: IntakeIdempotency::ReceiverDedup,
        timeout_ms: 10_000,
        auth_secret: sec_inline.clone(),
        auth_secret_file: sec_path.clone(),
    };

    let (bind_a_path, _) = write_herdr_remote_binding(HerdrRemoteBindingSpec {
        team_dir: &team_a,
        team_name: "xteam",
        bin: &herdr_bin,
        sock: &sock_a_path,
        reg: &reg_a,
        local_ctx: ctx_a.clone(),
        remote_ctx: ctx_b.clone(),
        pane: "w1:p-a",
        local_session: "sess-a1",
        remote: remote_a_to_b,
    });
    let (bind_b_path, _) = write_orca_remote_binding(OrcaRemoteBindingSpec {
        team_dir: &team_b,
        team_name: "xteam",
        bin: &orca_bin,
        reg: &reg_b,
        local_ctx: ctx_b.clone(),
        remote_ctx: ctx_a.clone(),
        handle: "term_b",
        local_session: "sess-b1",
        incarnation: "inc-b1",
        remote: remote_b_to_a,
    });

    write_receive_policy(
        &policy_b_path,
        "host-b",
        vec![AuthorizedPeer {
            binding_id: "pair-ab-1".into(),
            sender_host_id: "host-a".into(),
            sender_role: role_a.into(),
            target_host_id: "host-b".into(),
            target_role: role_b.into(),
            target_binding: bind_b_path.clone(),
            expected_target_session_ref: Some("sess-b1".into()),
            expected_sender_session_ref: Some("sess-a1".into()),
            auth_secret: sec_inline.clone(),
            auth_secret_file: sec_path.clone(),
        }],
    );
    write_receive_policy(
        &policy_a_path,
        "host-a",
        vec![AuthorizedPeer {
            binding_id: "pair-ab-1".into(),
            sender_host_id: "host-b".into(),
            sender_role: role_b.into(),
            target_host_id: "host-a".into(),
            target_role: role_a.into(),
            target_binding: bind_a_path.clone(),
            expected_target_session_ref: Some("sess-a1".into()),
            expected_sender_session_ref: Some("sess-b1".into()),
            auth_secret: sec_inline,
            auth_secret_file: sec_path,
        }],
    );

    DualHostEnv {
        _tmp: tmp,
        base,
        _sock_a: sock_a,
        team_a,
        team_b,
        reg_b,
        bind_a_path,
        bind_b_path,
        policy_a_path,
        policy_b_path,
        log_a,
        log_b,
        ctx_b,
    }
}

fn make_endpoint(use_ssh: bool, host: &str, policy: &Path) -> EndpointUri {
    if use_ssh {
        EndpointUri::Ssh {
            user: Some("ops".into()),
            host: host.into(),
            port: Some(2222),
            remote_config: policy.display().to_string(),
            remote_bin: Some(CREWMOOR_BIN.into()),
        }
    } else {
        EndpointUri::File {
            path: policy.to_path_buf(),
        }
    }
}

fn make_secret_pair(base: &Path, secret_file: bool) -> (Option<String>, Option<PathBuf>) {
    if secret_file {
        let p = base.join("shared.hmac.key");
        fs::write(&p, "shared-cross-host-hmac-secret-v1\n").unwrap();
        (None, Some(p))
    } else {
        (Some("inline-hmac-secret-v1".into()), None)
    }
}

fn send_via_cli(binding_path: &Path, msg: &Message, envs: &[(&str, &str)]) -> Output {
    let msg_path = binding_path
        .parent()
        .unwrap()
        .join(format!("msg-{}.json", msg.id));
    fs::write(&msg_path, serde_json::to_vec(msg).unwrap()).unwrap();
    run_cli(
        &[
            "message",
            "send",
            binding_path.to_str().unwrap(),
            msg_path.to_str().unwrap(),
        ],
        envs,
    )
}

#[test]
fn scenario_1_same_machine_heterogeneous_herdr_orca_bidirectional_file_endpoint_and_zero_write() {
    let env = setup_dual_host("lead", "reviewer", false, false);
    // Notice: standard business message JSON without host fields works seamlessly when roles differ.
    let task_msg = make_business_msg(
        "m-file-1",
        "lead",
        "reviewer",
        None,
        None,
        None,
        "Please verify commit abc123 on Orca preview",
    );
    let out_a = send_via_cli(&env.bind_a_path, &task_msg, &[]);
    assert!(
        out_a.status.success(),
        "Host A -> Host B failed: {}",
        String::from_utf8_lossy(&out_a.stderr)
    );
    let send_doc_a: Value = serde_json::from_slice(&out_a.stdout).unwrap();
    assert_eq!(send_doc_a["transport"], "remote-accepted");
    assert!(
        fs::read_to_string(&env.log_b)
            .unwrap()
            .contains("Please verify commit abc123 on Orca preview")
    );

    // Host B (Orca) sends correlated reply_to back to Host A (Herdr) using exact same CLI format.
    let reply_msg = make_business_msg(
        "m-file-reply-1",
        "reviewer",
        "lead",
        None,
        None,
        Some("m-file-1"),
        "Preview verified on Orca",
    );
    let out_b = send_via_cli(&env.bind_b_path, &reply_msg, &[]);
    assert!(
        out_b.status.success(),
        "Host B -> Host A reply failed: {}",
        String::from_utf8_lossy(&out_b.stderr)
    );
    assert!(
        fs::read_to_string(&env.log_a)
            .unwrap()
            .contains("Preview verified on Orca")
    );

    // Verify strictly zero-write read-only query & trace on BOTH sides.
    let before = tree_snapshot(&env.base);
    assert_bidirectional_query_and_trace(&env, "m-file-1", "m-file-reply-1", "lead", "reviewer");
    let after = tree_snapshot(&env.base);
    assert_eq!(before, after, "read-only query and trace must not write");
}

fn assert_bidirectional_query_and_trace(
    env: &DualHostEnv,
    orig_id: &str,
    reply_id: &str,
    role_a: &str,
    role_b: &str,
) {
    for (label, bind_path, team_dir) in [
        ("host-a", &env.bind_a_path, &env.team_a),
        ("host-b", &env.bind_b_path, &env.team_b),
    ] {
        let q = run_cli(
            &["message", "query", bind_path.to_str().unwrap(), orig_id],
            &[],
        );
        assert!(q.status.success(), "{label} query failed");
        let doc: Value = serde_json::from_slice(&q.stdout).unwrap();
        assert_eq!(doc["from"], role_a, "{label}: {doc}");
        assert_eq!(doc["to"], role_b, "{label}: {doc}");
        assert_eq!(doc["from_host"], "host-a", "{label}: {doc}");
        assert_eq!(doc["to_host"], "host-b", "{label}: {doc}");
        assert_eq!(doc["from_session_ref"], "sess-a1", "{label}: {doc}");
        assert_eq!(doc["to_session_ref"], "sess-b1", "{label}: {doc}");
        assert_eq!(doc["delivery"]["status"], "channel_accepted", "{label}");
        assert_eq!(doc["reply"]["status"], "found", "{label}: {doc}");
        assert_eq!(doc["reply"]["replies"][0]["id"], reply_id, "{label}");
        assert_eq!(doc["reply"]["replies"][0]["from_host"], "host-b", "{label}");
        assert_eq!(doc["reply"]["replies"][0]["from_session_ref"], "sess-b1");
        assert_eq!(doc["business_completion"], "unknown", "{label}");

        let qc = run_cli(
            &[
                "message",
                "query",
                "--compact",
                bind_path.to_str().unwrap(),
                orig_id,
            ],
            &[],
        );
        assert!(qc.status.success());
        let qc_text = String::from_utf8_lossy(&qc.stdout);
        assert!(qc_text.contains(&format!("host-a/{role_a} → host-b/{role_b}")));
        assert!(qc_text.contains("业务完成：unknown"));

        let tr = trace::trace_team(team_dir, false).unwrap();
        assert_eq!(tr.business_completion, "unknown");
        assert_eq!(tr.agent_state, "unknown");
        let has_chain = tr
            .chains
            .iter()
            .any(|c| c.root_message_id == orig_id && c.message_ids.iter().any(|m| m == reply_id));
        assert!(has_chain);
        let has_event = tr.events.iter().any(|e| {
            e.message_id.as_deref() == Some(orig_id)
                && e.host_id.as_deref() == Some("host-a")
                && e.target_host_id.as_deref() == Some("host-b")
                && e.session_ref.as_deref() == Some("sess-a1")
        });
        assert!(has_event);
    }
}

#[test]
fn scenario_2_cross_machine_ssh_bidirectional_handoff_via_real_crewmoor_receive_subprocess() {
    let env = setup_dual_host("lead", "reviewer", true, true);
    let argv_log = env.base.join("ssh-argv.jsonl");
    let bridge = make_ssh_bridge(&env.base.join("ssh-bridge.py"), &argv_log, "exec");
    let envs = [(CREWMOOR_SSH_BIN_ENV, bridge.to_str().unwrap())];

    let msg = make_business_msg(
        "m-ssh-1",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Cross-host SSH delivery to Host B",
    );
    let out_a = send_via_cli(&env.bind_a_path, &msg, &envs);
    assert!(
        out_a.status.success(),
        "SSH A->B failed: {}",
        String::from_utf8_lossy(&out_a.stderr)
    );

    let reply = make_business_msg(
        "m-ssh-reply-1",
        "reviewer",
        "lead",
        Some("host-b"),
        Some("host-a"),
        Some("m-ssh-1"),
        "Cross-host SSH reply back to Host A",
    );
    let out_b = send_via_cli(&env.bind_b_path, &reply, &envs);
    assert!(
        out_b.status.success(),
        "SSH B->A failed: {}",
        String::from_utf8_lossy(&out_b.stderr)
    );

    // Verify hardened SSH flags were passed on both invocations.
    let calls: Vec<Vec<String>> = fs::read_to_string(&argv_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(calls.len(), 2);
    for argv in &calls {
        assert!(argv.iter().any(|a| a == "-T"));
        assert!(argv.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert!(
            argv.windows(2)
                .any(|w| w == ["-o", "ClearAllForwardings=yes"])
        );
        assert!(argv.windows(2).any(|w| w == ["-o", "ControlMaster=no"]));
        assert!(argv.windows(2).any(|w| w == ["-o", "ControlPersist=no"]));
        assert!(argv.windows(2).any(|w| w == ["-p", "2222"]));
        assert!(argv.iter().any(|a| a == "--"));
    }
    assert_bidirectional_query_and_trace(&env, "m-ssh-1", "m-ssh-reply-1", "lead", "reviewer");
}

#[test]
fn scenario_3_same_role_name_on_two_hosts_uniquely_addressed_without_collision() {
    let env = setup_dual_host("worker", "worker", false, false);

    // Ambiguous omission of from_host/to_host when both sides share role "worker" must fail closed.
    let ambiguous = make_business_msg("m-ambig", "worker", "worker", None, None, None, "hi");
    let bad_out = send_via_cli(&env.bind_a_path, &ambiguous, &[]);
    assert!(!bad_out.status.success());
    assert!(
        String::from_utf8_lossy(&bad_out.stderr).contains("ambiguous role name"),
        "{}",
        String::from_utf8_lossy(&bad_out.stderr)
    );

    // Explicit host_id disambiguates host-a/worker -> host-b/worker and reverse reply cleanly.
    let req = make_business_msg(
        "m-same-1",
        "worker",
        "worker",
        Some("host-a"),
        Some("host-b"),
        None,
        "Work item from host-a/worker to host-b/worker",
    );
    let out_a = send_via_cli(&env.bind_a_path, &req, &[]);
    assert!(
        out_a.status.success(),
        "{}",
        String::from_utf8_lossy(&out_a.stderr)
    );

    let rep = make_business_msg(
        "m-same-reply-1",
        "worker",
        "worker",
        Some("host-b"),
        Some("host-a"),
        Some("m-same-1"),
        "Reply from host-b/worker to host-a/worker",
    );
    let out_b = send_via_cli(&env.bind_b_path, &rep, &[]);
    assert!(
        out_b.status.success(),
        "{}",
        String::from_utf8_lossy(&out_b.stderr)
    );

    assert_bidirectional_query_and_trace(&env, "m-same-1", "m-same-reply-1", "worker", "worker");
}

fn signed_valid_request(id: &str, content: &str) -> RemoteIntakeRequest {
    let msg = make_business_msg(
        id,
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        content,
    );
    let hash = message::payload_sha256(&msg).unwrap();
    let mut req = RemoteIntakeRequest {
        schema_version: CURRENT_SCHEMA_VERSION,
        binding_id: "pair-ab-1".into(),
        team: "xteam".into(),
        sender: LogicalAddress {
            host_id: "host-a".into(),
            role: "lead".into(),
            session_ref: Some("sess-a1".into()),
        },
        target: LogicalAddress {
            host_id: "host-b".into(),
            role: "reviewer".into(),
            session_ref: Some("sess-b1".into()),
        },
        expected_session_ref: Some("sess-b1".into()),
        payload_sha256: hash,
        auth_mac: None,
        message: msg,
    };
    req.auth_mac = Some(compute_intake_mac(b"inline-hmac-secret-v1", &req).unwrap());
    req
}

#[test]
fn scenario_4_unauthorized_wrong_binding_tampered_payload_bad_auth_fail_closed_before_target() {
    let env = setup_dual_host("lead", "reviewer", false, false);
    let base_req = signed_valid_request("m-sec-1", "legit payload");

    // 1. Unauthorized sender
    let mut unauth = base_req.clone();
    unauth.sender.host_id = "host-evil".into();
    unauth.message.from_host = Some("host-evil".into());
    assert_rejected_pre_touch(&env, &unauth, "unauthorized_sender");

    // 2. Wrong binding_id
    let mut bad_bid = base_req.clone();
    bad_bid.binding_id = "wrong-binding".into();
    assert_rejected_pre_touch(&env, &bad_bid, "binding_mismatch");

    // 3. Wrong target host
    let mut bad_host = base_req.clone();
    bad_host.target.host_id = "host-other".into();
    bad_host.message.to_host = Some("host-other".into());
    assert_rejected_pre_touch(&env, &bad_host, "binding_mismatch");

    // 4. Tampered payload (digest mismatch)
    let mut tampered = base_req.clone();
    tampered.message.content = "TAMPERED".into();
    assert_rejected_pre_touch(&env, &tampered, "payload_tampered");

    // 5. Missing auth_mac and invalid auth_mac
    let mut no_mac = base_req.clone();
    no_mac.auth_mac = None;
    assert_rejected_pre_touch(&env, &no_mac, "auth_failed");

    let mut wrong_mac = base_req.clone();
    wrong_mac.auth_mac = Some("0".repeat(64));
    assert_rejected_pre_touch(&env, &wrong_mac, "auth_failed");

    // 6. Direct CLI `crewmoor receive --config ... --compact` fails closed with non-zero exit.
    let cli_out = run_cli_stdin(
        &[
            "receive",
            "--config",
            env.policy_b_path.to_str().unwrap(),
            "--compact",
        ],
        &serde_json::to_vec(&wrong_mac).unwrap(),
    );
    assert!(!cli_out.status.success());
    assert!(
        String::from_utf8_lossy(&cli_out.stdout).contains("rejected_before_submit"),
        "{}",
        String::from_utf8_lossy(&cli_out.stdout)
    );
    assert!(
        !env.log_b.exists(),
        "fail-closed rejections must never touch or inject into target container"
    );
}

fn assert_rejected_pre_touch(env: &DualHostEnv, req: &RemoteIntakeRequest, expected_kind: &str) {
    let rec = handle_intake_path(&env.policy_b_path, req, &message::Native).unwrap();
    assert_eq!(rec.status, ReceiveStatus::RejectedBeforeSubmit);
    assert_eq!(rec.failure_kind.as_deref(), Some(expected_kind));
    assert!(
        !env.log_b.exists(),
        "target container was touched on {expected_kind}"
    );
}

#[test]
fn scenario_5_session_replaced_refused_disconnect_unconfirmed_and_late_reply_attributed_to_old() {
    let env = setup_dual_host("lead", "reviewer", true, false);

    // Part A: Disconnect after submit over SSH -> sender marks unconfirmed, raises escalation,
    // never auto-resends or redirects!
    let argv_log = env.base.join("ssh-drop.jsonl");
    let drop_bridge = make_ssh_bridge(
        &env.base.join("ssh-drop.py"),
        &argv_log,
        "drop_after_delivery",
    );
    let drop_envs = [(CREWMOOR_SSH_BIN_ENV, drop_bridge.to_str().unwrap())];
    let msg_orig = make_business_msg(
        "m-orig-1",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Original task to sess-b1",
    );
    let drop_out = send_via_cli(&env.bind_a_path, &msg_orig, &drop_envs);
    assert!(!drop_out.status.success());
    let q_unconf = run_cli(
        &[
            "message",
            "query",
            env.bind_a_path.to_str().unwrap(),
            "m-orig-1",
        ],
        &[],
    );
    let q_doc: Value = serde_json::from_slice(&q_unconf.stdout).unwrap();
    assert_eq!(q_doc["delivery"]["status"], "unconfirmed");
    assert_eq!(q_doc["delivery"]["failure_kind"], "remote_receipt_lost");
    let esc_a = escalation::list(&env.team_a, true).unwrap();
    assert!(
        esc_a
            .escalations
            .iter()
            .any(|e| e.kind == EscalationKind::UnconfirmedDelivery),
        "expected unconfirmed_delivery escalation on Host A"
    );
    let calls_count = fs::read_to_string(&argv_log).unwrap().lines().count();
    assert_eq!(calls_count, 1, "must never auto-resend on unconfirmed");

    // Part B: Target session on Host B changes BEFORE next submit -> refused before submit,
    // raises SessionRejected escalation, zero prompt injection into new session.
    let flag_path = env
        .reg_b
        .join("instances")
        .join(&env.ctx_b.instance)
        .join("session-rejected.flag");
    fs::write(&flag_path, b"sess-b2").unwrap();
    let exec_bridge = make_ssh_bridge(&env.base.join("ssh-exec.py"), &argv_log, "exec");
    let exec_envs = [(CREWMOOR_SSH_BIN_ENV, exec_bridge.to_str().unwrap())];
    let log_b_before = fs::read_to_string(&env.log_b).unwrap_or_default();

    let msg_after_change = make_business_msg(
        "m-after-change",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Must NOT reach replaced session sess-b2",
    );
    let rej_out = send_via_cli(&env.bind_a_path, &msg_after_change, &exec_envs);
    assert!(!rej_out.status.success());
    let q_rej = run_cli(
        &[
            "message",
            "query",
            env.bind_a_path.to_str().unwrap(),
            "m-after-change",
        ],
        &[],
    );
    let q_rej_doc: Value = serde_json::from_slice(&q_rej.stdout).unwrap();
    assert_eq!(q_rej_doc["delivery"]["status"], "rejected_before_submit");
    assert_eq!(q_rej_doc["delivery"]["failure_kind"], "session_changed");
    assert_eq!(
        fs::read_to_string(&env.log_b).unwrap_or_default(),
        log_b_before,
        "must not inject into replaced session"
    );
    let esc_b = escalation::list(&env.team_b, true).unwrap();
    assert!(
        esc_b
            .escalations
            .iter()
            .any(|e| e.kind == EscalationKind::SessionRejected),
        "expected session_rejected escalation on Host B"
    );

    // Part C: Late reply from OLD session sess-b1 arrives at Host A -> strictly attributed to
    // original m-orig-1 + sess-b1, NEVER misattributed to a newer session sess-b2!
    let mut late_reply_msg = make_business_msg(
        "m-late-reply-1",
        "reviewer",
        "lead",
        Some("host-b"),
        Some("host-a"),
        Some("m-orig-1"),
        "Late reply from old session sess-b1",
    );
    late_reply_msg.from_session_ref = Some("sess-b1".into());
    late_reply_msg.to_session_ref = Some("sess-a1".into());
    let late_hash = message::payload_sha256(&late_reply_msg).unwrap();
    let mut late_req = RemoteIntakeRequest {
        schema_version: CURRENT_SCHEMA_VERSION,
        binding_id: "pair-ab-1".into(),
        team: "xteam".into(),
        sender: LogicalAddress {
            host_id: "host-b".into(),
            role: "reviewer".into(),
            session_ref: Some("sess-b1".into()),
        },
        target: LogicalAddress {
            host_id: "host-a".into(),
            role: "lead".into(),
            session_ref: Some("sess-a1".into()),
        },
        expected_session_ref: Some("sess-a1".into()),
        payload_sha256: late_hash,
        auth_mac: None,
        message: late_reply_msg,
    };
    late_req.auth_mac = Some(compute_intake_mac(b"inline-hmac-secret-v1", &late_req).unwrap());
    let late_rec = handle_intake_path(&env.policy_a_path, &late_req, &message::Native).unwrap();
    assert_eq!(late_rec.status, ReceiveStatus::Accepted, "{late_rec:?}");

    // Original binding query finds the late reply strictly attributed to m-orig-1 and sess-b1!
    let q_late = run_cli(
        &[
            "message",
            "query",
            env.bind_a_path.to_str().unwrap(),
            "m-orig-1",
        ],
        &[],
    );
    let q_late_doc: Value = serde_json::from_slice(&q_late.stdout).unwrap();
    assert_eq!(q_late_doc["reply"]["status"], "found");
    assert_eq!(q_late_doc["reply"]["replies"][0]["id"], "m-late-reply-1");
    assert_eq!(
        q_late_doc["reply"]["replies"][0]["from_session_ref"],
        "sess-b1"
    );

    // A newer binding pinning sess-b2 must NOT receive or misattribute the old sess-b1 reply!
    assert_late_reply_not_misattributed_to_new_session(&env, &late_req);
}

fn assert_late_reply_not_misattributed_to_new_session(
    env: &DualHostEnv,
    late_req: &RemoteIntakeRequest,
) {
    let new_policy = env.base.join("host-a/receive-v2.json");
    write_receive_policy(
        &new_policy,
        "host-a",
        vec![AuthorizedPeer {
            binding_id: "pair-ab-2".into(),
            sender_host_id: "host-b".into(),
            sender_role: "reviewer".into(),
            target_host_id: "host-a".into(),
            target_role: "lead".into(),
            target_binding: env.bind_a_path.clone(),
            expected_target_session_ref: Some("sess-a1".into()),
            expected_sender_session_ref: Some("sess-b2".into()),
            auth_secret: Some("inline-hmac-secret-v1".into()),
            auth_secret_file: None,
        }],
    );
    let mut misdirected = late_req.clone();
    misdirected.binding_id = "pair-ab-2".into();
    misdirected.auth_mac =
        Some(compute_intake_mac(b"inline-hmac-secret-v1", &misdirected).unwrap());
    let rec = handle_intake_path(&new_policy, &misdirected, &message::Native).unwrap();
    assert_eq!(rec.status, ReceiveStatus::RejectedBeforeSubmit);
    assert_eq!(rec.failure_kind.as_deref(), Some("session_changed"));
}

#[test]
fn scenario_6_receiver_idempotency_conflict_and_cmra_0x61_explicit_resend() {
    let env = setup_dual_host("lead", "reviewer", true, false);
    let argv_log = env.base.join("ssh-dedup.jsonl");
    let drop_bridge = make_ssh_bridge(
        &env.base.join("ssh-drop-dedup.py"),
        &argv_log,
        "drop_after_delivery",
    );
    let exec_bridge = make_ssh_bridge(&env.base.join("ssh-exec-dedup.py"), &argv_log, "exec");

    // Step 1: Send via drop_bridge -> Host B delivers ONCE & commits ledger, then SSH drops receipt.
    let msg = make_business_msg(
        "m-dedup-1",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Deliver exactly once",
    );
    let drop_out = send_via_cli(
        &env.bind_a_path,
        &msg,
        &[(CREWMOOR_SSH_BIN_ENV, drop_bridge.to_str().unwrap())],
    );
    assert!(!drop_out.status.success());
    assert_eq!(count_prompt_deliveries(&env.log_b), 1);

    // Step 2: Explicit operator `crewmoor message resend` (CMRA 0x61 gated!) succeeds via
    // ReceiverDedup WITHOUT re-injecting into Host B's Orca terminal!
    let msg_path = env.base.join("m-dedup-1.json");
    fs::write(&msg_path, serde_json::to_vec(&msg).unwrap()).unwrap();
    let resend_out = run_cli(
        &[
            "message",
            "resend",
            env.bind_a_path.to_str().unwrap(),
            msg_path.to_str().unwrap(),
        ],
        &[(CREWMOOR_SSH_BIN_ENV, exec_bridge.to_str().unwrap())],
    );
    assert!(
        resend_out.status.success(),
        "explicit CMRA-gated resend failed: {}",
        String::from_utf8_lossy(&resend_out.stderr)
    );
    let resend_doc: Value = serde_json::from_slice(&resend_out.stdout).unwrap();
    assert_eq!(resend_doc["transport"], "remote-dedup");
    assert_eq!(
        count_prompt_deliveries(&env.log_b),
        1,
        "idempotent resend must NOT re-inject into target agent"
    );

    // Step 3: Duplicate (binding_id, message_id) with CONFLICTING payload fails closed!
    let conflict_req = signed_valid_request("m-dedup-1", "CONFLICTING PAYLOAD");
    let conflict_rec =
        handle_intake_path(&env.policy_b_path, &conflict_req, &message::Native).unwrap();
    assert_eq!(conflict_rec.status, ReceiveStatus::RejectedBeforeSubmit);
    assert_eq!(
        conflict_rec.failure_kind.as_deref(),
        Some("payload_conflict")
    );
    assert_eq!(count_prompt_deliveries(&env.log_b), 1);

    // Step 4: Second explicit resend after acceptance is refused by CMRA 0x61 (DenyNotUnconfirmed).
    let second_resend = run_cli(
        &[
            "message",
            "resend",
            env.bind_a_path.to_str().unwrap(),
            msg_path.to_str().unwrap(),
        ],
        &[(CREWMOOR_SSH_BIN_ENV, exec_bridge.to_str().unwrap())],
    );
    assert!(!second_resend.status.success());
    assert!(
        String::from_utf8_lossy(&second_resend.stderr).contains("CMRA"),
        "{}",
        String::from_utf8_lossy(&second_resend.stderr)
    );

    // Step 5: AtMostOnce remote binding refuses explicit resend via CMRA 0x61 (DenyAtMostOnce).
    assert_at_most_once_remote_resend_refused_by_cmra(&env);
}

fn count_prompt_deliveries(log_path: &Path) -> usize {
    let Ok(text) = fs::read_to_string(log_path) else {
        return 0;
    };
    text.matches("\n---\n").count()
}

struct FailingRemoteTransport(Cell<usize>);
impl RemoteTransport for FailingRemoteTransport {
    fn deliver(
        &self,
        _endpoint: &EndpointUri,
        req: &RemoteIntakeRequest,
        _timeout: Duration,
    ) -> crewmoor::Result<ReceiveReceipt> {
        self.0.set(self.0.get() + 1);
        Ok(ReceiveReceipt {
            schema_version: CURRENT_SCHEMA_VERSION,
            recorded_ms: 1,
            binding_id: req.binding_id.clone(),
            message_id: req.message.id.clone(),
            sender: req.sender.clone(),
            target: req.target.clone(),
            status: ReceiveStatus::Unconfirmed,
            deduplicated: false,
            transport: None,
            failure_kind: Some("remote_unconfirmed".into()),
            detail: Some("simulated ambiguous post-submit failure".into()),
            business_completion: "unknown".into(),
        })
    }
}

fn assert_at_most_once_remote_resend_refused_by_cmra(env: &DualHostEnv) {
    let mut binding = message::receipt::load_binding_readonly(&env.bind_a_path).unwrap();
    binding.remote.as_mut().unwrap().intake_idempotency = IntakeIdempotency::AtMostOnce;
    assert_eq!(
        remote_capabilities(IntakeIdempotency::AtMostOnce).endpoint_identity,
        EndpointIdentity::RemoteEndpoint
    );
    let alt_path = env.base.join("host-a/at-most-once-binding.json");
    fs::write(&alt_path, serde_json::to_vec(&binding).unwrap()).unwrap();

    let msg = make_business_msg(
        "m-amo-1",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "At-most-once test",
    );
    let rt = FailingRemoteTransport(Cell::new(0));
    assert!(
        message::send_with_remote_transport(&alt_path, &binding, &msg, &message::Native, &rt)
            .is_err()
    );
    assert_eq!(rt.0.get(), 1);

    let err =
        message::resend_with_remote_transport(&alt_path, &binding, &msg, &message::Native, &rt)
            .unwrap_err()
            .to_string();
    assert!(err.contains("at_most_once"), "{err}");
    assert_eq!(rt.0.get(), 1, "CMRA DenyAtMostOnce must block transport");
}

#[test]
fn ssh_timeout_kills_process_group_spawn_error_is_pre_submit_and_schema_v2_enforced() {
    let env = setup_dual_host("lead", "reviewer", true, false);
    let mut binding = message::receipt::load_binding_readonly(&env.bind_a_path).unwrap();
    binding.remote.as_mut().unwrap().timeout_ms = 200;
    fs::write(&env.bind_a_path, serde_json::to_vec(&binding).unwrap()).unwrap();

    // 1. Hung SSH subprocess + child process group killed & reaped cleanly within bounded timeout.
    let argv_log = env.base.join("ssh-hang.jsonl");
    let hang_bridge = make_ssh_bridge(&env.base.join("ssh-hang.py"), &argv_log, "hang");
    let msg_to = make_business_msg(
        "m-timeout-1",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Timeout test",
    );
    let start = std::time::Instant::now();
    let out = send_via_cli(
        &env.bind_a_path,
        &msg_to,
        &[(CREWMOOR_SSH_BIN_ENV, hang_bridge.to_str().unwrap())],
    );
    assert!(!out.status.success());
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "SSH timeout must kill process group promptly"
    );
    let q = run_cli(
        &[
            "message",
            "query",
            env.bind_a_path.to_str().unwrap(),
            "m-timeout-1",
        ],
        &[],
    );
    let q_doc: Value = serde_json::from_slice(&q.stdout).unwrap();
    assert_eq!(q_doc["delivery"]["status"], "unconfirmed");
    assert_eq!(q_doc["delivery"]["failure_kind"], "timeout");

    // 2. Non-existent SSH binary fails before submit (not unconfirmed).
    let msg_bad_bin = make_business_msg(
        "m-bad-ssh-bin",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Bad ssh bin",
    );
    let out_bad = send_via_cli(
        &env.bind_a_path,
        &msg_bad_bin,
        &[(CREWMOOR_SSH_BIN_ENV, "/nonexistent/crewmoor-ssh-missing")],
    );
    assert!(!out_bad.status.success());
    let q_bad = run_cli(
        &[
            "message",
            "query",
            env.bind_a_path.to_str().unwrap(),
            "m-bad-ssh-bin",
        ],
        &[],
    );
    let q_bad_doc: Value = serde_json::from_slice(&q_bad.stdout).unwrap();
    assert_eq!(q_bad_doc["delivery"]["status"], "rejected_before_submit");

    // 3. Schema v2 deny_unknown_fields on remote binding and receive policy.
    let mut bad_bind: Value = serde_json::from_slice(&fs::read(&env.bind_a_path).unwrap()).unwrap();
    bad_bind["remote"]["unknown_extra"] = json!(true);
    assert!(serde_json::from_value::<Binding>(bad_bind).is_err());

    let mut bad_policy: Value =
        serde_json::from_slice(&fs::read(&env.policy_b_path).unwrap()).unwrap();
    bad_policy["invented"] = json!(1);
    assert!(serde_json::from_value::<ReceivePolicy>(bad_policy).is_err());

    // 4. Remote binding role mismatch fails closed on load.
    let mut bad_role_bind: Value =
        serde_json::from_slice(&fs::read(&env.bind_a_path).unwrap()).unwrap();
    bad_role_bind["remote"]["remote_address"]["role"] = json!("wrong-role");
    assert!(serde_json::from_value::<Binding>(bad_role_bind).is_err());
}

fn make_mock_herdr_antigravity(
    path: &Path,
    prompt_log: &Path,
    pane: &str,
    status: &str,
) -> PathBuf {
    let body = format!(
        r#"#!/usr/bin/env python3
import json, sys
args = [a for a in sys.argv[1:] if a != "--json"]
if len(args) >= 2 and args[0] == "--socket":
    args = args[2:]
agent_obj = {{
    "agent": "agy",
    "pane_id": "{pane}",
    "terminal_id": "term-{pane}",
    "workspace_id": "w1",
    "agent_status": "{status}",
    "screen_detection_skipped": True
}}
if args[:2] == ["agent", "get"]:
    print(json.dumps({{"agent": agent_obj}}))
elif args[:2] == ["agent", "prompt"]:
    with open("{log}", "a", encoding="utf-8") as fh:
        fh.write(args[-1] + "\n")
    print(json.dumps({{"type": "agent_prompted", "agent": agent_obj}}))
else:
    sys.stderr.write(f"unexpected herdr args: {{args}}\n")
    sys.exit(1)
"#,
        log = prompt_log.display()
    );
    make_exec(path, &body)
}

fn make_mock_orca_slow(
    path: &Path,
    prompt_log: &Path,
    handle: &str,
    incarnation: &str,
    sleep_secs: &str,
) -> PathBuf {
    let body = format!(
        r#"#!/usr/bin/env python3
import json, sys, time
args = sys.argv[1:]
if args and args[0] == "status":
    print(json.dumps({{
        "ok": True,
        "_meta": {{"runtimeId": "rt-orca-b"}},
        "result": {{
            "runtime": {{
                "reachable": True,
                "state": "ready",
                "runtimeId": "rt-orca-b",
                "appVersion": "1.4.329",
                "capabilities": ["terminal.prompt-delivery.v1"]
            }}
        }}
    }}))
elif args[:2] == ["terminal", "show"]:
    print(json.dumps({{
        "ok": True,
        "_meta": {{"runtimeId": "rt-orca-b"}},
        "result": {{
            "terminal": {{
                "handle": "{handle}",
                "connected": True,
                "orphaned": False,
                "writable": True,
                "incarnationId": "{incarnation}",
                "worktreeId": "wt-b",
                "ptyId": "pty-b",
                "executionHostId": "host-b"
            }}
        }}
    }}))
elif args[:2] == ["terminal", "send"]:
    time.sleep({sleep_secs})
    text = args[args.index("--text") + 1]
    with open("{log}", "a", encoding="utf-8") as fh:
        fh.write(text + "\n---\n")
    print(json.dumps({{
        "ok": True,
        "meta": {{"runtimeId": "rt-orca-b"}},
        "result": {{
            "send": {{
                "handle": "{handle}",
                "accepted": True,
                "submitted": True,
                "requestId": "11111111-2222-4333-8444-555555555555",
                "provider": "orca-host"
            }}
        }}
    }}))
else:
    sys.stderr.write(f"unexpected orca args: {{args}}\n")
    sys.exit(1)
"#,
        log = prompt_log.display()
    );
    make_exec(path, &body)
}

fn invoke_agy_pre_invocation(reg: &Path, instance: &str, conv: &str, prompt: &str) -> Output {
    let payload = json!({
        "hookEventName": "PreInvocation",
        "conversationId": conv,
        "lastUserInput": prompt
    })
    .to_string();
    let mut child = Command::new(CREWMOOR_BIN)
        .args(["feedback", "hook", "antigravity"])
        .arg(reg)
        .arg("--deliver")
        .env(feedback::INSTANCE_ENV, instance)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

struct AgyReceiveEnv {
    _tmp: tempfile::TempDir,
    reg_b: PathBuf,
    bind_b_path: PathBuf,
    policy_b_path: PathBuf,
    prompt_log: PathBuf,
    instance_b: String,
    _sock_b: UnixListener,
}

fn setup_antigravity_receiver(status: &str) -> AgyReceiveEnv {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().to_path_buf();
    let reg_b = base.join("reg-b");
    let team_b = base.join("team-b");
    let cwd_b = base.join("cwd-b");
    fs::create_dir_all(&reg_b).unwrap();
    fs::create_dir_all(&team_b).unwrap();
    fs::create_dir_all(&cwd_b).unwrap();

    let sock_path = base.join("b.sock");
    let sock_b = UnixListener::bind(&sock_path).unwrap();
    let prompt_log = base.join("agy-prompts.log");
    let herdr_b = make_mock_herdr_antigravity(&base.join("herdr-b"), &prompt_log, "w1:p2", status);
    let agy_bin = make_exec(&base.join("agy"), "#!/bin/sh\nexit 0\n");

    let ctx_b = feedback::register(
        &reg_b,
        Registration {
            team: "xteam".into(),
            role: "reviewer".into(),
            task: "issue-156".into(),
            cwd: cwd_b.clone(),
            agent: AgentKind::Antigravity,
            agent_version: None,
            evidence: Evidence::Synthetic,
            native_session_id: Some("conv-b1".into()),
        },
    )
    .unwrap();
    if status == "working" {
        let out = invoke_agy_pre_invocation(&reg_b, &ctx_b.instance, "conv-b1", "busy");
        assert!(out.status.success());
    }

    let mut role_b = make_role("reviewer", &cwd_b, &agy_bin);
    role_b.agent = AgentKind::Antigravity;
    write_team_json(
        &team_b,
        Runtime::Tui,
        &herdr_b,
        Some(&sock_path),
        &reg_b,
        "reviewer",
        vec![role_b],
    );

    let fake_a = feedback::Context {
        registration: Registration {
            team: "xteam".into(),
            role: "lead".into(),
            task: "issue-156".into(),
            cwd: cwd_b,
            agent: AgentKind::Codex,
            agent_version: None,
            evidence: Evidence::Synthetic,
            native_session_id: Some("sess-a1".into()),
        },
        instance: "remote-a".into(),
    };
    let remote_b = RemotePeerBinding {
        binding_id: "bind-agy".into(),
        local_side: RemoteLocalSide::Dispatcher,
        local_address: LogicalAddress {
            host_id: "host-b".into(),
            role: "reviewer".into(),
            session_ref: Some("conv-b1".into()),
        },
        remote_address: LogicalAddress {
            host_id: "host-a".into(),
            role: "lead".into(),
            session_ref: Some("sess-a1".into()),
        },
        endpoint: EndpointUri::File {
            path: base.join("unused.json"),
        },
        intake_idempotency: IntakeIdempotency::ReceiverDedup,
        auth_secret: Some("agy-secret".into()),
        auth_secret_file: None,
        timeout_ms: 5_000,
    };
    let (bind_b_path, _) = write_herdr_remote_binding(HerdrRemoteBindingSpec {
        team_dir: &team_b,
        team_name: "xteam",
        bin: &herdr_b,
        sock: &sock_path,
        reg: &reg_b,
        local_ctx: ctx_b.clone(),
        remote_ctx: fake_a,
        pane: "w1:p2",
        local_session: "conv-b1",
        remote: remote_b,
    });

    let policy = ReceivePolicy {
        schema_version: CURRENT_SCHEMA_VERSION,
        host_id: "host-b".into(),
        peers: vec![AuthorizedPeer {
            binding_id: "bind-agy".into(),
            sender_host_id: "host-a".into(),
            sender_role: "lead".into(),
            target_host_id: "host-b".into(),
            target_role: "reviewer".into(),
            target_binding: bind_b_path.clone(),
            expected_sender_session_ref: Some("sess-a1".into()),
            expected_target_session_ref: Some("conv-b1".into()),
            auth_secret: Some("agy-secret".into()),
            auth_secret_file: None,
        }],
    };
    let policy_b_path = base.join("policy-b.json");
    fs::write(&policy_b_path, serde_json::to_vec_pretty(&policy).unwrap()).unwrap();

    AgyReceiveEnv {
        _tmp: tmp,
        reg_b,
        bind_b_path,
        policy_b_path,
        prompt_log,
        instance_b: ctx_b.instance,
        _sock_b: sock_b,
    }
}

fn signed_agy_req(id: &str, content: &str) -> RemoteIntakeRequest {
    let mut msg = make_business_msg(
        id,
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        content,
    );
    msg.from_session_ref = Some("sess-a1".into());
    msg.to_session_ref = Some("conv-b1".into());
    let hash = message::payload_sha256(&msg).unwrap();
    let mut req = RemoteIntakeRequest {
        schema_version: CURRENT_SCHEMA_VERSION,
        binding_id: "bind-agy".into(),
        team: "xteam".into(),
        sender: LogicalAddress {
            host_id: "host-a".into(),
            role: "lead".into(),
            session_ref: Some("sess-a1".into()),
        },
        target: LogicalAddress {
            host_id: "host-b".into(),
            role: "reviewer".into(),
            session_ref: Some("conv-b1".into()),
        },
        expected_session_ref: Some("conv-b1".into()),
        payload_sha256: hash,
        auth_mac: None,
        message: msg,
    };
    req.auth_mac = Some(compute_intake_mac(b"agy-secret", &req).unwrap());
    req
}

#[test]
fn audit_1_antigravity_queued_and_sync_hook_injected_and_orca_effective_binding_id() {
    // Part A: Busy local Antigravity target -> ticket-queued, NOT pre-committed; duplicate while
    // queued deduplicates; real PreInvocation hook claims & injects & commits to intake-ledger.
    let queued_env = setup_antigravity_receiver("working");
    let req_q = signed_agy_req("m-agy-q1", "Queued task for busy Antigravity");
    let rec1 = handle_intake_path(&queued_env.policy_b_path, &req_q, &message::Native).unwrap();
    assert_eq!(rec1.status, ReceiveStatus::Accepted, "{rec1:?}");
    assert_eq!(rec1.transport.as_deref(), Some("ticket-queued"));
    assert!(
        message::dedup::is_accepted(
            &queued_env.reg_b,
            &queued_env.instance_b,
            "bind-agy",
            "m-agy-q1"
        )
        .unwrap()
        .is_none(),
        "ticket-queued must NOT pre-commit intake-ledger before hook claim"
    );

    // Duplicate while still queued returns AlreadyAccepted without queuing a second ticket.
    let rec_dup = handle_intake_path(&queued_env.policy_b_path, &req_q, &message::Native).unwrap();
    assert_eq!(rec_dup.status, ReceiveStatus::AlreadyAccepted);
    assert!(rec_dup.deduplicated);
    let prompt_lines: Vec<_> = fs::read_to_string(&queued_env.prompt_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(prompt_lines.len(), 1);
    let ticket_line = prompt_lines[0].clone();

    // Conflicting payload while still queued is rejected before submit.
    let conflict_q = signed_agy_req("m-agy-q1", "Tampered conflicting task");
    let rec_conf =
        handle_intake_path(&queued_env.policy_b_path, &conflict_q, &message::Native).unwrap();
    assert_eq!(rec_conf.status, ReceiveStatus::RejectedBeforeSubmit);
    assert_eq!(rec_conf.failure_kind.as_deref(), Some("payload_conflict"));

    // Real PreInvocation hook claims the queued ticket -> must inject (NOT refuse!) and commit.
    let hook_out = invoke_agy_pre_invocation(
        &queued_env.reg_b,
        &queued_env.instance_b,
        "conv-b1",
        &ticket_line,
    );
    assert!(
        hook_out.status.success(),
        "hook stderr: {}",
        String::from_utf8_lossy(&hook_out.stderr)
    );
    let hook_stdout = String::from_utf8_lossy(&hook_out.stdout);
    assert!(
        hook_stdout.contains("Queued task for busy Antigravity"),
        "hook must inject queued remote task, got: {hook_stdout}"
    );
    let ledger = message::dedup::is_accepted(
        &queued_env.reg_b,
        &queued_env.instance_b,
        "bind-agy",
        "m-agy-q1",
    )
    .unwrap()
    .expect("hook claim must commit intake-ledger");
    assert_eq!(ledger.channel, "antigravity_hook");

    // Duplicate after hook claim returns AlreadyAccepted from intake-ledger.
    let rec_after =
        handle_intake_path(&queued_env.policy_b_path, &req_q, &message::Native).unwrap();
    assert_eq!(rec_after.status, ReceiveStatus::AlreadyAccepted);

    // Part B: Synchronous hook-injected Antigravity delivery returns Accepted (not AlreadyAccepted)
    // and records incoming receipt in receipts.jsonl.
    let sync_env = setup_antigravity_receiver("idle");
    let prompt_log_bg = sync_env.prompt_log.clone();
    let reg_bg = sync_env.reg_b.clone();
    let inst_bg = sync_env.instance_b.clone();
    let hook_thread = std::thread::spawn(move || {
        claim_first_agy_ticket(&prompt_log_bg, &reg_bg, &inst_bg);
    });

    let req_sync = signed_agy_req("m-agy-sync-1", "Synchronous Antigravity task");
    let rec_sync =
        handle_intake_path(&sync_env.policy_b_path, &req_sync, &message::Native).unwrap();
    hook_thread.join().unwrap();
    assert_eq!(rec_sync.status, ReceiveStatus::Accepted, "{rec_sync:?}");
    assert!(!rec_sync.deduplicated);
    assert_eq!(rec_sync.transport.as_deref(), Some("hook-injected"));
    let q_sync = run_cli(
        &[
            "message",
            "query",
            sync_env.bind_b_path.to_str().unwrap(),
            "m-agy-sync-1",
        ],
        &[],
    );
    assert!(q_sync.status.success());
    let q_sync_doc: Value = serde_json::from_slice(&q_sync.stdout).unwrap();
    assert_eq!(q_sync_doc["delivery"]["status"], "channel_accepted");

    // Part C: Orca local intake ledger uses binding.effective_binding_id() ("pair-ab-1").
    let orca_env = setup_dual_host("lead", "reviewer", false, true);
    let orca_msg = make_business_msg(
        "m-orca-key-1",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Verify Orca ledger key",
    );
    let out = send_via_cli(&orca_env.bind_a_path, &orca_msg, &[]);
    assert!(out.status.success());
    let bind_b = message::receipt::load_binding_readonly(&orca_env.bind_b_path).unwrap();
    let ledger_path = message::dedup::ledger_path(
        &bind_b.config.feedback_registry,
        &bind_b.dispatcher.context.instance,
    )
    .unwrap();
    let ledger_lines: Vec<Value> = fs::read_to_string(&ledger_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(ledger_lines.len(), 1);
    assert_eq!(ledger_lines[0]["binding_id"], "pair-ab-1");
}

fn claim_first_agy_ticket(prompt_log: &Path, reg: &Path, instance: &str) {
    for _ in 0..150 {
        let maybe_line = fs::read_to_string(prompt_log)
            .ok()
            .and_then(|t| t.lines().next().map(str::to_owned));
        if let Some(line) = maybe_line
            && line.starts_with("CM-")
        {
            let out = invoke_agy_pre_invocation(reg, instance, "conv-b1", &line);
            assert!(out.status.success());
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("Antigravity trigger ticket never appeared");
}

#[test]
fn audit_2_concurrent_receive_serializes_at_most_once_and_blocks_conflicting_injection() {
    let env = setup_dual_host("lead", "reviewer", false, false);
    // Replace Host B's mock orca with a slow mock (150ms) so concurrent calls overlap without lock.
    let bind_b = message::receipt::load_binding_readonly(&env.bind_b_path).unwrap();
    make_mock_orca_slow(
        &bind_b.config.runtime_binary,
        &env.log_b,
        "term_b",
        "inc-b1",
        "0.15",
    );

    let msg = make_business_msg(
        "m-conc-1",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Concurrent identical payload",
    );
    let bind_a = message::receipt::load_binding_readonly(&env.bind_a_path).unwrap();
    let req = crewmoor::remote::build_intake_request(
        &bind_a,
        bind_a.remote.as_ref().unwrap(),
        &bind_a.dispatcher,
        &msg,
    )
    .unwrap();

    let p1 = env.policy_b_path.clone();
    let p2 = env.policy_b_path.clone();
    let r1 = req.clone();
    let r2 = req;
    let t1 = std::thread::spawn(move || handle_intake_path(&p1, &r1, &message::Native).unwrap());
    let t2 = std::thread::spawn(move || handle_intake_path(&p2, &r2, &message::Native).unwrap());
    let res1 = t1.join().unwrap();
    let res2 = t2.join().unwrap();
    let statuses = [res1.status, res2.status];
    assert!(statuses.contains(&ReceiveStatus::Accepted));
    assert!(statuses.contains(&ReceiveStatus::AlreadyAccepted));
    let injected_count = fs::read_to_string(&env.log_b)
        .unwrap()
        .matches("---")
        .count();
    assert_eq!(
        injected_count, 1,
        "must inject at most once under concurrency"
    );

    // Concurrent conflicting payload on a new message_id must inject only ONE payload.
    let msg_a = make_business_msg(
        "m-conc-2",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Payload alpha",
    );
    let msg_b = make_business_msg(
        "m-conc-2",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Payload beta conflict",
    );
    let req_a = crewmoor::remote::build_intake_request(
        &bind_a,
        bind_a.remote.as_ref().unwrap(),
        &bind_a.dispatcher,
        &msg_a,
    )
    .unwrap();
    let req_b = crewmoor::remote::build_intake_request(
        &bind_a,
        bind_a.remote.as_ref().unwrap(),
        &bind_a.dispatcher,
        &msg_b,
    )
    .unwrap();
    let p3 = env.policy_b_path.clone();
    let p4 = env.policy_b_path.clone();
    let t3 = std::thread::spawn(move || handle_intake_path(&p3, &req_a, &message::Native).unwrap());
    let t4 = std::thread::spawn(move || handle_intake_path(&p4, &req_b, &message::Native).unwrap());
    let res3 = t3.join().unwrap();
    let res4 = t4.join().unwrap();
    let s2 = [res3.status, res4.status];
    assert!(s2.contains(&ReceiveStatus::Accepted));
    assert!(s2.contains(&ReceiveStatus::RejectedBeforeSubmit));
    let total_injected = fs::read_to_string(&env.log_b)
        .unwrap()
        .matches("---")
        .count();
    assert_eq!(
        total_injected, 2,
        "conflicting concurrent call must never inject into target"
    );
}

#[test]
fn audit_3_4_6_session_ref_mac_tampering_late_reply_gaps_and_same_role_escalation() {
    // Finding #3: unsigned / mismatched inner message.from_session_ref & to_session_ref rejected.
    let env = setup_dual_host("lead", "reviewer", false, true);
    let bind_a = message::receipt::load_binding_readonly(&env.bind_a_path).unwrap();
    let base_msg = make_business_msg(
        "m-sess-spoof",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Session integrity check",
    );
    let valid_req = crewmoor::remote::build_intake_request(
        &bind_a,
        bind_a.remote.as_ref().unwrap(),
        &bind_a.dispatcher,
        &base_msg,
    )
    .unwrap();

    // 3a. Tampering inner message.from_session_ref without updating MAC fails closed.
    let mut bad_from_sess = valid_req.clone();
    bad_from_sess.message.from_session_ref = Some("spoofed-sess".into());
    let r1 = handle_intake_path(&env.policy_b_path, &bad_from_sess, &message::Native).unwrap();
    assert_eq!(r1.status, ReceiveStatus::RejectedBeforeSubmit);
    assert_eq!(r1.failure_kind.as_deref(), Some("binding_mismatch"));

    // 3b. Clearing sender.session_ref while leaving inner message.from_session_ref fails closed.
    let mut bad_null_sender = valid_req.clone();
    bad_null_sender.sender.session_ref = None;
    let r2 = handle_intake_path(&env.policy_b_path, &bad_null_sender, &message::Native).unwrap();
    assert_eq!(r2.status, ReceiveStatus::RejectedBeforeSubmit);

    // 3c. Tampering inner message.to_session_ref fails closed.
    let mut bad_to_sess = valid_req.clone();
    bad_to_sess.message.to_session_ref = Some("spoofed-target".into());
    let r3 = handle_intake_path(&env.policy_b_path, &bad_to_sess, &message::Native).unwrap();
    assert_eq!(r3.status, ReceiveStatus::RejectedBeforeSubmit);
    assert_eq!(r3.failure_kind.as_deref(), Some("binding_mismatch"));

    // 3d. Removing inner from_session_ref while keeping outer sender.session_ref breaks auth_mac.
    let mut mac_tamper = valid_req;
    mac_tamper.message.from_session_ref = None;
    let r4 = handle_intake_path(&env.policy_b_path, &mac_tamper, &message::Native).unwrap();
    assert_eq!(r4.status, ReceiveStatus::RejectedBeforeSubmit);
    assert_eq!(r4.failure_kind.as_deref(), Some("auth_failed"));
    assert!(!env.log_b.exists());

    // Finding #4: Later RejectedBeforeSubmit targeting sess-b2 must NOT overwrite sess-b1 origin,
    // and session-less reply (from_session_ref = None) must NOT attach to session-pinned origin.
    let mut orig_msg = make_business_msg(
        "m-attr-1",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Origin to sess-b1",
    );
    orig_msg.from_session_ref = Some("sess-a1".into());
    orig_msg.to_session_ref = Some("sess-b1".into());
    let unconfirmed_err: crewmoor::Result<message::Receipt<'_>> =
        Err(Box::new(crewmoor::remote::RemoteUnconfirmedError {
            kind: "remote_receipt_lost",
            detail: "transport dropped after submit".into(),
        }));
    message::receipt::record_outcome(&env.bind_a_path, &bind_a, &orig_msg, &unconfirmed_err)
        .unwrap();

    let mut later_rejected = orig_msg;
    later_rejected.to_session_ref = Some("sess-b2".into());
    let refused_err: crewmoor::Result<message::Receipt<'_>> =
        Err(Box::new(crewmoor::remote::RemoteRefusalError {
            kind: "session_changed",
            detail: "target session replaced".into(),
        }));
    message::receipt::record_outcome(&env.bind_a_path, &bind_a, &later_rejected, &refused_err)
        .unwrap();

    // Allow session-less sender in Host A's policy to verify receipt attribution rejects None.
    let mut pol_a: ReceivePolicy =
        serde_json::from_slice(&fs::read(&env.policy_a_path).unwrap()).unwrap();
    pol_a.peers[0].expected_sender_session_ref = None;
    fs::write(
        &env.policy_a_path,
        serde_json::to_vec_pretty(&pol_a).unwrap(),
    )
    .unwrap();

    let sessionless_reply = make_business_msg(
        "m-attr-reply-none",
        "reviewer",
        "lead",
        Some("host-b"),
        Some("host-a"),
        Some("m-attr-1"),
        "Unattributed reply without session_ref",
    );
    let mut req_none = RemoteIntakeRequest {
        schema_version: CURRENT_SCHEMA_VERSION,
        binding_id: "pair-ab-1".into(),
        team: "xteam".into(),
        sender: LogicalAddress {
            host_id: "host-b".into(),
            role: "reviewer".into(),
            session_ref: None,
        },
        target: LogicalAddress {
            host_id: "host-a".into(),
            role: "lead".into(),
            session_ref: Some("sess-a1".into()),
        },
        expected_session_ref: Some("sess-a1".into()),
        payload_sha256: message::payload_sha256(&sessionless_reply).unwrap(),
        auth_mac: None,
        message: sessionless_reply,
    };
    req_none.auth_mac =
        Some(compute_intake_mac(b"shared-cross-host-hmac-secret-v1", &req_none).unwrap());
    let rec_none = handle_intake_path(&env.policy_a_path, &req_none, &message::Native).unwrap();
    assert_eq!(rec_none.status, ReceiveStatus::Accepted, "{rec_none:?}");

    // Legitimate late reply from old session sess-b1 MUST attach to m-attr-1.
    let mut old_session_reply = make_business_msg(
        "m-attr-reply-b1",
        "reviewer",
        "lead",
        Some("host-b"),
        Some("host-a"),
        Some("m-attr-1"),
        "Late reply from sess-b1",
    );
    old_session_reply.from_session_ref = Some("sess-b1".into());
    old_session_reply.to_session_ref = Some("sess-a1".into());
    let mut req_b1 = RemoteIntakeRequest {
        schema_version: CURRENT_SCHEMA_VERSION,
        binding_id: "pair-ab-1".into(),
        team: "xteam".into(),
        sender: LogicalAddress {
            host_id: "host-b".into(),
            role: "reviewer".into(),
            session_ref: Some("sess-b1".into()),
        },
        target: LogicalAddress {
            host_id: "host-a".into(),
            role: "lead".into(),
            session_ref: Some("sess-a1".into()),
        },
        expected_session_ref: Some("sess-a1".into()),
        payload_sha256: message::payload_sha256(&old_session_reply).unwrap(),
        auth_mac: None,
        message: old_session_reply,
    };
    req_b1.auth_mac =
        Some(compute_intake_mac(b"shared-cross-host-hmac-secret-v1", &req_b1).unwrap());
    let rec_b1 = handle_intake_path(&env.policy_a_path, &req_b1, &message::Native).unwrap();
    assert_eq!(rec_b1.status, ReceiveStatus::Accepted, "{rec_b1:?}");

    let q_attr = run_cli(
        &[
            "message",
            "query",
            env.bind_a_path.to_str().unwrap(),
            "m-attr-1",
        ],
        &[],
    );
    assert!(q_attr.status.success());
    let q_attr_doc: Value = serde_json::from_slice(&q_attr.stdout).unwrap();
    assert_eq!(q_attr_doc["to_session_ref"], "sess-b1");
    assert_eq!(q_attr_doc["reply"]["count"], 1);
    assert_eq!(q_attr_doc["reply"]["replies"][0]["id"], "m-attr-reply-b1");
    assert_eq!(
        q_attr_doc["reply"]["replies"][0]["from_session_ref"],
        "sess-b1"
    );

    // Finding #6: Same-role cross-host escalation attributes remote target instance + hosts.
    let same_env = setup_dual_host("worker", "worker", false, false);
    let same_bind_a = message::receipt::load_binding_readonly(&same_env.bind_a_path).unwrap();
    let mut same_policy_b: ReceivePolicy =
        serde_json::from_slice(&fs::read(&same_env.policy_b_path).unwrap()).unwrap();
    same_policy_b.peers[0].expected_target_session_ref = Some("sess-b-changed".into());
    fs::write(
        &same_env.policy_b_path,
        serde_json::to_vec_pretty(&same_policy_b).unwrap(),
    )
    .unwrap();

    let same_msg = make_business_msg(
        "m-same-esc",
        "worker",
        "worker",
        Some("host-a"),
        Some("host-b"),
        None,
        "Trigger same-role session_changed escalation",
    );
    let esc_out = send_via_cli(&same_env.bind_a_path, &same_msg, &[]);
    assert!(!esc_out.status.success());

    let escs = escalation::list(&same_env.team_a, true).unwrap();
    let rec = escs
        .escalations
        .iter()
        .find(|e| e.message_id.as_deref() == Some("m-same-esc"))
        .expect("session_changed escalation must be recorded");
    assert_eq!(rec.kind, EscalationKind::SessionRejected);
    assert_eq!(
        rec.instance.as_deref(),
        Some(same_bind_a.worker.context.instance.as_str()),
        "must attribute remote worker instance, not local dispatcher instance"
    );
    assert_ne!(
        rec.instance.as_deref(),
        Some(same_bind_a.dispatcher.context.instance.as_str())
    );
    assert!(rec.summary.contains("host-a/worker -> host-b/worker"));
    assert_eq!(rec.detail["from_host"], "host-a");
    assert_eq!(rec.detail["to_host"], "host-b");

    // Verify new remote failure kinds round-trip cleanly through receipts.jsonl + message query.
    let lock_busy_msg = make_business_msg(
        "m-kind-lock-busy",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Lock busy refusal record",
    );
    let lock_busy_err: crewmoor::Result<message::Receipt<'_>> =
        Err(Box::new(crewmoor::remote::RemoteRefusalError {
            kind: "receive_lock_busy",
            detail: "receive lock timed out before submit".into(),
        }));
    message::receipt::record_outcome(&env.bind_a_path, &bind_a, &lock_busy_msg, &lock_busy_err)
        .unwrap();

    let post_conflict_msg = make_business_msg(
        "m-kind-post-conflict",
        "lead",
        "reviewer",
        Some("host-a"),
        Some("host-b"),
        None,
        "Post-submit conflict record",
    );
    let post_conflict_err: crewmoor::Result<message::Receipt<'_>> =
        Err(Box::new(crewmoor::remote::RemoteUnconfirmedError {
            kind: "payload_conflict_after_submit",
            detail: "conflicting payload observed after submit".into(),
        }));
    message::receipt::record_outcome(
        &env.bind_a_path,
        &bind_a,
        &post_conflict_msg,
        &post_conflict_err,
    )
    .unwrap();

    let q_lock = run_cli(
        &[
            "message",
            "query",
            env.bind_a_path.to_str().unwrap(),
            "m-kind-lock-busy",
        ],
        &[],
    );
    assert!(q_lock.status.success());
    let q_lock_doc: Value = serde_json::from_slice(&q_lock.stdout).unwrap();
    assert_eq!(q_lock_doc["delivery"]["status"], "rejected_before_submit");
    assert_eq!(q_lock_doc["delivery"]["failure_kind"], "receive_lock_busy");

    let q_conf = run_cli(
        &[
            "message",
            "query",
            env.bind_a_path.to_str().unwrap(),
            "m-kind-post-conflict",
        ],
        &[],
    );
    assert!(q_conf.status.success());
    let q_conf_doc: Value = serde_json::from_slice(&q_conf.stdout).unwrap();
    assert_eq!(q_conf_doc["delivery"]["status"], "unconfirmed");
    assert_eq!(
        q_conf_doc["delivery"]["failure_kind"],
        "payload_conflict_after_submit"
    );
}
