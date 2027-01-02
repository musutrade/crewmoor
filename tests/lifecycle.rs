#[path = "support/app_checks.rs"]
mod app_checks;
#[path = "support/common.rs"]
mod common;
#[path = "support/environment_checks.rs"]
mod environment_checks;
#[path = "support/project_checks.rs"]
mod project_checks;
#[path = "support/schema_checks.rs"]
mod schema_checks;
use crewmoor::{
    config::{self, AgentKind, Runtime},
    core, engine,
    native::{self, Native, Runner, strings},
    process,
    record::Record,
    tui,
};
use serde_json::{Value, json};
use std::{
    fs,
    process::Command,
    time::{Duration, Instant},
};

#[test]
fn native_launches_use_owned_handles_and_keep_hook_status_unknown() {
    for runtime in [Runtime::Tui, Runtime::Core] {
        for agent in [AgentKind::Codex, AgentKind::Claude, AgentKind::Antigravity] {
            let (dir, mut cfg, fake) = common::setup(runtime.clone());
            cfg.agent = agent.clone();
            cfg.agent_args = match agent {
                AgentKind::Codex => strings(&["--no-alt-screen"]),
                AgentKind::Claude => strings(&["--model", "claude-test-model"]),
                AgentKind::Antigravity => strings(&[
                    "--model",
                    "Gemini Test",
                    "--effort",
                    "high",
                    "--mode",
                    "plan",
                    "--sandbox",
                ]),
                AgentKind::OpenCode => Vec::new(),
            };
            *fake.minimal_agent.borrow_mut() = agent == AgentKind::Claude;
            let mut r = engine::launch(cfg, &dir.path().join("i"), &fake).unwrap();
            assert!(r.process_verified);
            assert_eq!(r.accepted, Some(true));
            assert_eq!(r.agent_status, "unknown");
            engine::verified_process(&r).unwrap();
            let args = match runtime {
                Runtime::Tui => tui::launch_args(&r).unwrap(),
                Runtime::Core => core::launch_args(&r).unwrap(),
                Runtime::Orca => unreachable!(),
            };
            assert!(fake.calls.borrow().contains(&args));
            assert_native_contract(&r, &fake);
            engine::inspect(&mut r, &fake).unwrap();
            assert_eq!(r.agent_status, "unknown");
            engine::stop(&mut r, &fake).unwrap();
            assert_eq!(r.phase, crewmoor::record::Phase::Stopped);
            assert!(r.binding().is_err());
            assert!(*fake.stopped.borrow());
            assert!(process::exited(r.agent_process.as_ref().unwrap()).unwrap());
        }
    }
}
fn assert_native_contract(r: &Record, fake: &common::Fake) {
    let calls = fake.calls.borrow();
    let prefix = match r.config.runtime {
        Runtime::Tui => "agent",
        Runtime::Core => "run",
        Runtime::Orca => unreachable!(),
    };
    let call = calls
        .iter()
        .find(|a| a.first().map(String::as_str) == Some(prefix))
        .unwrap();
    let boundary = call.iter().position(|a| a == "--").unwrap();
    let mut expected = Vec::new();
    if r.config.runtime == Runtime::Core {
        expected.push(env!("CARGO_BIN_EXE_transport-fixture").to_owned());
        if r.config.agent == AgentKind::Codex {
            expected.push("--no-daemon".into());
        }
    } else {
        assert_eq!(
            &call[3..7],
            strings(&[
                "--kind",
                r.config.agent.executable_name(),
                "--pane",
                "w1:p1"
            ])
        );
    }
    expected.extend(r.config.agent_args.clone());
    assert_eq!(&call[boundary + 1..], expected);
    if r.config.agent == AgentKind::Claude {
        let invalid = call
            .iter()
            .any(|a| ["--no-daemon", "--no-alt-screen", "-m"].contains(&a.as_str()));
        assert!(!invalid);
    }
}
#[test]
fn official_tui_arguments_do_not_repeat_host_alias_flags_or_poll_state() {
    let (_dir, r, fake) = common::launch(Runtime::Tui);
    assert_eq!(
        tui::launch_args(&r).unwrap(),
        strings(&[
            "agent",
            "start",
            "test-team-probe",
            "--kind",
            "codex",
            "--pane",
            "w1:p1",
            "--timeout",
            "5000",
            "--"
        ])
    );
    let starts = fake
        .calls
        .borrow()
        .iter()
        .filter(|a| a.first().map(String::as_str) == Some("agent"))
        .count();
    assert_eq!(starts, 1);
    let semantic_call = fake
        .calls
        .borrow()
        .iter()
        .flatten()
        .any(|a| a == "wait" || a == "prompt");
    assert!(!semantic_call);
}

#[test]
fn antigravity_config_alias_preserves_interactive_launch() {
    let agent: AgentKind = serde_json::from_value(json!("agy")).unwrap();
    assert_eq!(agent, AgentKind::Antigravity);
    assert_eq!(serde_json::to_value(&agent).unwrap(), "antigravity");
    config::validate_args(
        &agent,
        &strings(&[
            "--add-dir",
            "/tmp/other",
            "--dangerously-skip-permissions",
            "--settings",
            "{\"trustedWorkspaces\":[\"/tmp/other\"]}",
        ]),
    )
    .unwrap();
    for args in [
        &["--print", "text"][..],
        &["--prompt-interactive", "text"],
        &["--continue"],
        &["--conversation", "old"],
        &["--mode", "unknown"],
        &["--effort", "unknown"],
        &["--settings"],
    ] {
        assert!(config::validate_args(&agent, &strings(args)).is_err());
    }
}

#[test]
fn trust_cwd_emits_session_only_native_flags_for_antigravity_and_codex_only() {
    let (dir, mut agy_cfg, _) = common::setup(Runtime::Core);
    agy_cfg.agent = AgentKind::Antigravity;
    agy_cfg.trust_cwd = true;
    agy_cfg.initial_prompt = Some("start".into());
    agy_cfg.validate().unwrap();
    let expected_json = json!({"trustedWorkspaces": [dir.path()]}).to_string();
    let agy_args = agy_cfg.argv();
    assert_eq!(
        &agy_args[1..],
        strings(&[
            "--settings",
            &expected_json,
            "--prompt-interactive",
            "start",
        ])
    );

    // Explicit Antigravity --settings conflicts with trust_cwd.
    agy_cfg.agent_args = strings(&["--settings", "{}"]);
    assert!(agy_cfg.validate().is_err());
    agy_cfg.agent_args.clear();

    // Control characters in cwd are rejected when trust_cwd is enabled.
    let bad_cwd = dir.path().join("bad\ndir");
    std::fs::create_dir(&bad_cwd).unwrap();
    agy_cfg.cwd = bad_cwd;
    assert!(agy_cfg.validate().is_err());

    let (dir2, mut codex_cfg, _) = common::setup(Runtime::Core);
    codex_cfg.agent = AgentKind::Codex;
    codex_cfg.agent_args = strings(&["--no-alt-screen"]);
    codex_cfg.trust_cwd = true;
    codex_cfg.validate().unwrap();
    let quoted = serde_json::Value::String(dir2.path().to_str().unwrap().into()).to_string();
    let codex_args = codex_cfg.native_args();
    assert_eq!(
        codex_args,
        strings(&[
            "--no-alt-screen",
            "-c",
            &format!("projects={{{quoted}={{trust_level=\"trusted\"}}}}"),
        ])
    );

    // Unsupported agents reject trust_cwd cleanly.
    for unsupported in [AgentKind::Claude, AgentKind::OpenCode] {
        let (_dir, mut cfg, _) = common::setup(Runtime::Tui);
        cfg.agent = unsupported;
        cfg.trust_cwd = true;
        assert!(cfg.validate().is_err());
        assert!(cfg.native_args().is_empty());
    }
}

#[test]
fn auto_compact_override_validates_format_and_injects_isolated_env_for_antigravity_only() {
    let (dir, mut agy_core, _) = common::setup(Runtime::Core);
    agy_core.agent = AgentKind::Antigravity;
    for valid in [
        "1", "120000", "120K", "120k", "0.5M", "0.5m", "1%", "50%", "100%",
    ] {
        agy_core.auto_compact_override = Some(valid.into());
        agy_core.validate().expect(valid);
    }
    for invalid in [
        "",
        " ",
        "120K ",
        " 120K",
        "120 K",
        "120K\n",
        "120K\0",
        "0",
        "-100",
        "+100",
        "0K",
        "0.0M",
        ".5M",
        "5.M",
        "1.2.3M",
        "0.0001K",
        "0%",
        "101%",
        "50.5%",
        "-5%",
        "%",
        "K",
        "M",
        "abc",
        "1e5",
        "1000000000000000000000000000000000",
    ] {
        agy_core.auto_compact_override = Some(invalid.into());
        assert!(
            agy_core.validate().is_err(),
            "expected rejection for {invalid:?}"
        );
    }

    // Non-Antigravity agents must reject auto_compact_override.
    for unsupported in [AgentKind::Codex, AgentKind::Claude, AgentKind::OpenCode] {
        let (_d, mut cfg, _) = common::setup(Runtime::Tui);
        cfg.agent = unsupported;
        cfg.auto_compact_override = Some("120K".into());
        assert!(cfg.validate().is_err());
    }

    // Core App and private Core launch_argv unset inherited marker and inject only when configured.
    agy_core.auto_compact_override = Some("120000".into());
    let record_with = Record::prepare(agy_core.clone(), &dir.path().join("with-override")).unwrap();
    let argv_with = crewmoor::core::launch_argv(&record_with);
    assert!(argv_with.windows(2).any(|w| {
        w == [
            "-u",
            crewmoor::config::ANTIGRAVITY_AUTO_COMPACT_OVERRIDE_ENV,
        ]
    }));
    assert!(argv_with.contains(&"AGY_CLI_AUTO_COMPACT_OVERRIDE=120000".into()));

    agy_core.auto_compact_override = None;
    agy_core.store = dir.path().join("bindings-without");
    agy_core.host_spec = Some(crewmoor::host::spec::HostConfig::HerdrCore {
        app: Some(crewmoor::app::Binding {
            session: "s".into(),
            socket: dir.path().join("s.sock"),
            core_id: "c1".into(),
            machine: "m1".into(),
            space_id: Some("sp".into()),
            tab_id: Some("tb".into()),
        }),
        app_target: None,
        team_project: None,
    });
    let record_without = Record::prepare(agy_core, &dir.path().join("without-override")).unwrap();
    let argv_without = crewmoor::core::launch_argv(&record_without);
    assert!(argv_without.windows(2).any(|w| {
        w == [
            "-u",
            crewmoor::config::ANTIGRAVITY_AUTO_COMPACT_OVERRIDE_ENV,
        ]
    }));
    assert!(
        !argv_without
            .iter()
            .any(|a| a.starts_with("AGY_CLI_AUTO_COMPACT_OVERRIDE="))
    );

    // TUI workspace_args and tab_args inject --env only when configured.
    let (dir_tui, mut agy_tui, _) = common::setup(Runtime::Tui);
    agy_tui.agent = AgentKind::Antigravity;
    agy_tui.auto_compact_override = Some("0.5M".into());
    let rec_tui = Record::prepare(agy_tui.clone(), &dir_tui.path().join("tui-with")).unwrap();
    let ws_args = crewmoor::tui::workspace_args(&rec_tui);
    let tab_args = crewmoor::tui::tab_args(&rec_tui, "w1");
    for args in [ws_args, tab_args] {
        assert!(
            args.windows(2)
                .any(|w| { w == ["--env", "AGY_CLI_AUTO_COMPACT_OVERRIDE=0.5M"] })
        );
    }
    agy_tui.auto_compact_override = None;
    agy_tui.store = dir_tui.path().join("bindings-tui-none");
    let rec_tui_none = Record::prepare(agy_tui, &dir_tui.path().join("tui-none")).unwrap();
    assert!(
        !crewmoor::tui::workspace_args(&rec_tui_none)
            .iter()
            .any(|a| a.contains("AGY_CLI_AUTO_COMPACT_OVERRIDE"))
    );
}
#[test]
fn ambiguous_start_does_not_resend_and_process_location_is_independent() {
    for runtime in [Runtime::Tui, Runtime::Core] {
        for agent in [AgentKind::Codex, AgentKind::Claude, AgentKind::Antigravity] {
            uncertain_initial_prompt(runtime.clone(), agent);
        }
    }
}
fn uncertain_initial_prompt(runtime: Runtime, agent: AgentKind) {
    let (dir, mut cfg, fake) = common::setup(runtime.clone());
    cfg.agent = agent;
    cfg.initial_prompt = Some("一次初始化：\"中文\"".into());
    *fake.ambiguous.borrow_mut() = true;
    let root = dir.path().join("i");
    let outcome = engine::launch(cfg.clone(), &root, &fake);
    let mut r = match runtime {
        Runtime::Tui => outcome.unwrap(),
        Runtime::Core => {
            assert!(
                outcome
                    .unwrap_err()
                    .to_string()
                    .contains("input outcome unknown")
            );
            Record::load(&root).unwrap()
        }
        Runtime::Orca => unreachable!(),
    };
    assert!(r.request_issued);
    assert_eq!(r.accepted, None);
    assert_eq!(r.process_verified, runtime == Runtime::Tui);
    if runtime == Runtime::Tui {
        assert_eq!(r.request_error.as_deref(), Some("timeout"));
    } else {
        assert_eq!(r.phase, crewmoor::record::Phase::UnknownOutcome);
        assert!(r.handle.is_none());
    }
    let calls = fake.calls.borrow().len();
    assert!(engine::launch(cfg, &root, &fake).is_err());
    assert_eq!(fake.calls.borrow().len(), calls);
    assert_eq!(
        fake.calls
            .borrow()
            .iter()
            .flatten()
            .filter(|a| a.as_str() == "一次初始化：\"中文\"")
            .count(),
        1
    );
    assert_eq!(
        Record::load(&root)
            .unwrap()
            .config
            .initial_prompt
            .as_deref(),
        Some("一次初始化：\"中文\"")
    );
    if r.config.agent == AgentKind::Antigravity {
        assert!(fake.calls.borrow().iter().any(|args| {
            args.ends_with(&strings(&["--prompt-interactive", "一次初始化：\"中文\""]))
        }));
    }
    if runtime == Runtime::Tui {
        engine::stop(&mut r, &fake).unwrap();
    }
}
#[test]
fn missing_agent_process_is_not_launch_success_but_owned_native_pane_can_end() {
    for runtime in [Runtime::Tui, Runtime::Core] {
        let (dir, cfg, fake) = common::setup(runtime);
        *fake.no_agent.borrow_mut() = true;
        let mut r = engine::launch(cfg, &dir.path().join("i"), &fake).unwrap();
        assert!(!r.process_verified);
        assert!(r.agent_process.is_none());
        assert_eq!(r.agent_status, "unknown");
        engine::stop(&mut r, &fake).unwrap();
        assert_eq!(r.phase, crewmoor::record::Phase::Stopped);
    }
}
#[test]
fn extra_user_resources_survive_and_prevent_instance_stop_and_binding_release() {
    for runtime in [Runtime::Tui, Runtime::Core] {
        let (_dir, mut r, fake) = common::launch(runtime);
        *fake.extra.borrow_mut() = true;
        engine::stop(&mut r, &fake).unwrap();
        assert_eq!(r.phase, crewmoor::record::Phase::PartialStop);
        assert!(r.binding().is_ok());
        assert!(!*fake.stopped.borrow());
        assert!(process::exited(r.agent_process.as_ref().unwrap()).unwrap());
        process::same(r.server.as_ref().unwrap()).unwrap();
    }
}
#[test]
fn native_target_changes_refuse_before_any_close_or_kill() {
    for runtime in [Runtime::Tui, Runtime::Core] {
        let (_dir, mut r, fake) = common::launch(runtime);
        *fake.changed.borrow_mut() = true;
        assert!(engine::stop(&mut r, &fake).is_err());
        assert!(!*fake.closed.borrow());
        assert!(!*fake.finished.borrow());
        assert!(r.binding().is_ok());
    }
}
#[test]
fn core_owner_generation_argv_and_cwd_must_match_returned_target() {
    let (_dir, r, fake) = common::launch(Runtime::Core);
    for key in ["address", "created_ms", "argv", "cwd", "labels"] {
        let mut value = fake.terminal(&r);
        value[key] = Value::Null;
        assert!(core::verify_target(&r, &value).is_err());
    }
}
#[test]
fn missing_optional_display_and_process_fields_do_not_become_semantic_state() {
    let (dir, cfg, fake) = common::setup(Runtime::Core);
    *fake.omit_name.borrow_mut() = true;
    let r = engine::launch(cfg, &dir.path().join("i"), &fake).unwrap();
    assert!(r.native_name.is_none());
    let (_dir, mut r, fake) = common::launch(Runtime::Tui);
    *fake.missing_process.borrow_mut() = true;
    engine::inspect(&mut r, &fake).unwrap();
    assert!(!r.process_verified);
    assert_eq!(r.agent_status, "unknown");
    engine::stop(&mut r, &fake).unwrap();
}
#[test]
fn observations_do_not_persist_unrelated_foreground_argv_or_container_status() {
    let (_dir, r, _fake) = common::launch(Runtime::Tui);
    let text = fs::read_to_string(r.root.join("record.json")).unwrap();
    assert!(!text.contains("synthetic-sensitive-unrelated-value"));
    assert!(!text.contains("interactive_ready"));
    assert!(!text.contains("agent_status\": \"working"));
}
#[test]
fn actual_exit_and_socket_guards_preserve_binding_on_failed_native_cleanup() {
    for failure in ["actor", "holder", "socket"] {
        let (_dir, mut r, fake) = common::launch(Runtime::Core);
        match failure {
            "actor" => *fake.leave_actor.borrow_mut() = true,
            "holder" => *fake.leave_holder.borrow_mut() = true,
            _ => *fake.leave_socket.borrow_mut() = true,
        }
        let result = engine::stop(&mut r, &fake);
        assert!(engine::preserve(&mut r, result).is_err());
        assert!(r.binding().is_ok());
        assert_eq!(
            Record::load(&r.root).unwrap().phase,
            crewmoor::record::Phase::UnknownOutcome
        );
    }
}
#[test]
fn record_binding_server_socket_and_operation_lock_protect_instance_identity() {
    let (dir, mut r, _fake) = common::launch(Runtime::Core);
    let lock = r.lock().unwrap();
    assert!(r.lock().is_err());
    drop(lock);
    assert!(Record::prepare(r.config.clone(), &dir.path().join("other")).is_err());
    r.set_socket_inode(Some(0));
    assert!(r.guard().is_err());
    r.server.as_mut().unwrap().start_ticks = "changed".into();
    assert!(r.guard().is_err());
    fs::write(r.config.store.join("test-team.json"), "other").unwrap();
    assert!(r.binding().is_err());
}
#[test]
fn preserved_unknown_errors_never_relaunch_or_erase_process_facts() {
    let (_dir, mut r, fake) = common::launch(Runtime::Core);
    let birth = r.agent_process.clone();
    *fake.fail.borrow_mut() = true;
    let result = engine::inspect(&mut r, &fake);
    assert!(engine::preserve(&mut r, result).is_err());
    assert_eq!(r.agent_process, birth);
    assert!(!r.process_verified);
}
#[test]
fn kind_configurations_reject_tasks_unknown_agents_and_native_control_bytes() {
    let dir = common::directory();
    let mut cfg = common::config(dir.path(), Runtime::Tui);
    cfg.validate().unwrap();
    for args in [
        strings(&["prompt"]),
        strings(&["--model"]),
        strings(&["--model", "x\ny"]),
    ] {
        cfg.agent_args = args;
        assert!(cfg.validate().is_err());
    }
    cfg.agent = AgentKind::Claude;
    cfg.agent_args = strings(&["--no-alt-screen"]);
    assert!(cfg.validate().is_err());
    cfg.agent_args = strings(&["--model", "model ' ; $(false)"]);
    cfg.validate().unwrap();
    let mut value = serde_json::to_value(cfg).unwrap();
    value["agent"] = json!("hermes");
    assert!(serde_json::from_value::<config::Config>(value).is_err());
}
#[test]
fn bounded_cli_transport_and_native_protocol_errors_remain_explicit() {
    let start = Instant::now();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_transport-fixture"));
    cmd.arg("stall");
    assert!(crewmoor::transport::output(&mut cmd, Duration::from_millis(30)).is_err());
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(native::payload(json!({"error":{"kind":"bad"}}), &Runtime::Core).is_err());
    assert!(engine::cli(&[]).is_err());
    let dir = common::directory();
    let cfg = common::config(dir.path(), Runtime::Core);
    native::versions_config(&cfg).unwrap();
    let r = Record::prepare(cfg, &dir.path().join("i")).unwrap();
    assert!(Native.call(&r, &strings(&["reply", "not json"])).is_err());
}
#[test]
fn native_absence_requires_not_found_and_pid_reuse_is_not_a_live_recorded_process() {
    let error = crewmoor::failure::NativeFailure {
        code: "not_found".into(),
        message: "absent".into(),
    };
    assert!(crewmoor::failure::require_absent(Err(Box::new(error))).is_ok());
    assert!(crewmoor::failure::require_absent(Ok(json!({}))).is_err());
    assert!(process::start_ticks("invalid").is_err());
    let mut identity = process::identity(std::process::id()).unwrap();
    identity.start_ticks = "old".into();
    assert!(process::exited(&identity).unwrap());
}

#[test]
fn native_tui_pane_run_accepts_its_actual_empty_success_acknowledgement() {
    let dir = common::directory();
    let cfg = common::config(dir.path(), Runtime::Core);
    let mut record = Record::prepare(cfg, &dir.path().join("i")).unwrap();
    let args = strings(&["pane", "run", "owned-pane", "blank-ack"]);
    assert!(Native.call(&record, &args).is_err());
    record.config.runtime = Runtime::Tui;
    assert_eq!(Native.call(&record, &args).unwrap(), Value::Null);
    assert!(Native.call(&record, &strings(&["blank-ack"])).is_err());
    assert!(
        Native
            .call(
                &record,
                &strings(&["pane", "run", "owned-pane", "fixture-failure"])
            )
            .is_err()
    );
}

#[test]
fn existing_codex_alias_supplies_one_no_daemon_without_running_authentication() {
    let dir = common::directory();
    let path = dir.path().join("argv.json");
    let executable = env!("CARGO_BIN_EXE_transport-fixture");
    let script = format!("alias codex='{executable} --no-daemon';\ncodex --model 'two words'");
    let status = Command::new("/bin/bash")
        .args([
            "--noprofile",
            "--norc",
            "-O",
            "expand_aliases",
            "-c",
            &script,
        ])
        .env("CREWMOOR_ARGV_EVIDENCE", &path)
        .status()
        .unwrap();
    assert!(status.success());
    let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        value["argv"],
        json!([executable, "--no-daemon", "--model", "two words"])
    );
    assert_eq!(value["argv"], value["kernel_argv"]);
}

#[test]
fn configuration_cli_versions_and_fake_native_boot_failures_do_not_start_models() {
    let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("crewmoor 0.1.0")
    );
    let dir = common::directory();
    let mut cfg = common::config(dir.path(), Runtime::Core);
    cfg.agent_args = strings(&["--no-daemon"]);
    cfg.validate().unwrap();
    assert_eq!(cfg.argv().iter().filter(|a| *a == "--no-daemon").count(), 1);
    let path = dir.path().join("config.toml");
    fs::write(&path, toml::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(engine::read_config(&path).unwrap().team, "test-team");
    for runtime in [Runtime::Core, Runtime::Tui] {
        let dir = common::directory();
        let cfg = common::config(dir.path(), runtime);
        let record = Record::prepare(cfg, &dir.path().join("i")).unwrap();
        assert!(Native.boot(&record).is_err());
    }
}

#[test]
fn public_cli_rejects_version_and_transport_failures_without_relaunch() {
    let (dir, cfg, _fake) = common::setup(Runtime::Core);
    let path = dir.path().join("bad-version.toml");
    fs::write(&path, toml::to_string(&cfg).unwrap()).unwrap();
    let fresh = dir.path().join("new-state");
    let args = vec![
        "launch".into(),
        path.display().to_string(),
        fresh.display().to_string(),
    ];
    assert!(engine::cli(&args).is_err());
    assert!(!fresh.exists());
    let (_dir, r, _fake) = common::launch(Runtime::Core);
    for command in ["inspect", "stop", "unsupported"] {
        assert!(engine::cli(&[command.into(), r.root.display().to_string()]).is_err());
    }
    let saved = Record::load(&r.root).unwrap();
    assert_eq!(saved.phase, crewmoor::record::Phase::UnknownOutcome);
    assert!(saved.binding().is_ok());
}

#[test]
fn owned_transport_exec_handshake_and_input_eof_flush_a_real_successful_exit() {
    use std::io::Read;
    let mut child = Command::new(env!("CARGO_BIN_EXE_transport-fixture"))
        .arg("hold")
        .env("CREWMOOR_TRANSPORT_HANDSHAKE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut marker = [0; 2];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut marker)
        .unwrap();
    assert_eq!(&marker, b"R\n");
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

#[test]
fn each_agent_allows_version_drift_but_still_enforces_runtime_version_and_kernel_executable() {
    for agent in [
        AgentKind::Codex,
        AgentKind::Claude,
        AgentKind::Antigravity,
        AgentKind::OpenCode,
    ] {
        assert_agent_version_unlocked_and_kernel_checked(agent);
    }
}

fn assert_agent_version_unlocked_and_kernel_checked(agent: AgentKind) {
    let dir = common::directory();
    let mut cfg = common::config(dir.path(), Runtime::Tui);
    cfg.agent = agent.clone();
    cfg.agent_version = Some("different agent version".into());
    assert!(native::versions_config(&cfg).is_ok());
    cfg.agent_version = None;
    assert!(native::versions_config(&cfg).is_ok());
    cfg.runtime_version = "wrong runtime version".into();
    assert!(native::versions_config(&cfg).is_err());

    let mut invalid = common::config(dir.path(), Runtime::Tui);
    invalid.agent = agent.clone();
    invalid.agent_executable = dir.path().join("missing-agent");
    assert!(invalid.validate().is_err());

    if agent == AgentKind::OpenCode {
        return;
    }
    let (dir, mut cfg, fake) = common::setup(Runtime::Tui);
    cfg.agent = agent;
    cfg.agent_version = None;
    cfg.agent_executable = "/bin/false".into();
    let root = dir.path().join("i");
    assert!(engine::launch(cfg, &root, &fake).is_err());
    let saved = Record::load(&root).unwrap();
    assert!(!saved.process_verified);
    assert_eq!(saved.agent_status, "unknown");
    assert!(saved.binding().is_ok());
}

#[test]
fn tui_closes_its_retained_empty_workspace_before_stopping_the_private_session() {
    let (_dir, mut r, fake) = common::launch(Runtime::Tui);
    engine::stop(&mut r, &fake).unwrap();
    assert!(*fake.workspace_closed.borrow());
    assert!(*fake.stopped.borrow());
    assert_eq!(r.phase, crewmoor::record::Phase::Stopped);
    let calls = fake.calls.borrow();
    let pane = calls
        .iter()
        .position(|a| a == &strings(&["pane", "close", "w1:p1"]))
        .unwrap();
    let workspace = calls
        .iter()
        .position(|a| a == &strings(&["workspace", "close", "w1"]))
        .unwrap();
    let session = calls
        .iter()
        .position(|a| a.first().map(String::as_str) == Some("session"))
        .unwrap();
    assert!(pane < workspace);
    assert!(workspace < session);
}

#[test]
fn tui_keeps_user_panes_tabs_and_unconfirmed_workspace_removal_partial() {
    for kind in ["pane", "tab", "retained"] {
        let (_dir, mut r, fake) = common::launch(Runtime::Tui);
        match kind {
            "pane" => *fake.extra_pane.borrow_mut() = true,
            "tab" => *fake.extra_tab.borrow_mut() = true,
            _ => *fake.leave_workspace.borrow_mut() = true,
        }
        engine::stop(&mut r, &fake).unwrap();
        assert!(*fake.closed.borrow());
        assert!(!*fake.workspace_closed.borrow());
        assert!(!*fake.stopped.borrow());
        assert!(r.binding().is_ok());
        assert_eq!(r.phase, crewmoor::record::Phase::PartialStop);
    }
}

#[test]
fn config_name_rejects_leading_or_trailing_hyphen_and_unstarted_record_releases_cleanly() {
    assert!(crewmoor::config::name("-lead").is_err());
    assert!(crewmoor::config::name("lead-").is_err());
    let (dir, cfg, fake) = common::setup(Runtime::Core);
    let mut record = Record::prepare(cfg, &dir.path().join("prepared")).unwrap();
    assert!(!record.request_issued);
    assert!(record.server.is_none());
    engine::stop(&mut record, &fake).unwrap();
    assert_eq!(record.phase, crewmoor::record::Phase::Stopped);
    assert!(record.binding().is_err());
}
