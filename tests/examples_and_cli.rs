//! Automated schema verification for all `examples/` files and CLI `--help`/`-h` coverage.
use crewmoor::{
    app,
    config::{Config, Runtime},
    engine, feedback, message, team,
};
use std::{collections::BTreeSet, fs, path::Path, process::Command};

#[test]
fn every_example_file_deserializes_with_current_schema_and_has_no_personal_paths() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut seen = BTreeSet::new();
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if path.is_dir() {
            seen.insert(name);
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("/home/gem"),
            "example {name} contains personal path"
        );
        seen.insert(name);
    }
    let configs = [
        "app-claude.toml",
        "app-project-claude.toml",
        "app-project-codex.toml",
        "core-claude.toml",
        "core.toml",
        "tui-antigravity.toml",
        "tui-claude.toml",
        "tui.toml",
    ];
    for name in configs {
        let mut config: Config =
            toml::from_str(&fs::read_to_string(dir.join(name)).unwrap()).unwrap();
        assert!(config.cwd.is_absolute(), "{name} cwd must be absolute");
        assert!(
            config.agent_executable.is_absolute(),
            "{name} agent_executable must be absolute"
        );
        config.cwd = dir.clone();
        config.agent_executable = std::path::PathBuf::from("/bin/true");
        config.validate().unwrap();
        assert!(seen.remove(name), "missing {name}");
    }
    let target = app::Binding::load(&dir.join("app-target.toml"), &Runtime::Core).unwrap();
    assert_eq!(target.session, "default");
    assert!(seen.remove("app-target.toml"));
    for name in [
        "team-core.toml",
        "team-tui.toml",
        "team-escalation-alma.toml",
    ] {
        team::read(&dir.join(name)).unwrap().validate().unwrap();
        assert!(seen.remove(name), "missing {name}");
    }
    let sink_pyc_dir = tempfile::tempdir().unwrap();
    verify_skill_file(
        &dir.join("alma-escalation-sink.py"),
        "alma-escalation-sink.py",
        sink_pyc_dir.path(),
    );
    assert!(
        seen.remove("alma-escalation-sink.py"),
        "missing alma-escalation-sink.py"
    );
    for name in [
        "team-generate-core.toml",
        "team-generate-tui.toml",
        "team-tool-policy.toml",
    ] {
        team::validate_template(&dir.join(name)).unwrap();
        assert!(seen.remove(name), "missing {name}");
    }
    for name in ["feedback-claude.json", "feedback-codex.json"] {
        let reg: feedback::Registration =
            serde_json::from_slice(&fs::read(dir.join(name)).unwrap()).unwrap();
        assert_eq!(reg.team, "example-team");
        assert!(seen.remove(name), "missing {name}");
    }
    let msg: message::Message =
        serde_json::from_slice(&fs::read(dir.join("message.json")).unwrap()).unwrap();
    msg.validate().unwrap();
    assert!(seen.remove("message.json"));
    verify_issue_team_skill(&dir.join("crewmoor-issue-team"));
    assert!(seen.remove("crewmoor-issue-team"));
    assert!(
        seen.is_empty(),
        "untested example files in examples/: {seen:?}"
    );
}

fn verify_issue_team_skill(skill: &Path) {
    let pyc_dir = tempfile::tempdir().unwrap();
    let expected = [
        "SKILL.md",
        "scripts/team-status.py",
        "scripts/batch-prepare.py",
        "scripts/batch-disband.py",
        "references/roles.json",
        "references/delivery-profiles.json",
        "references/projects/crewmoor.json",
        "references/tool-policy.md",
        "references/troubleshooting.md",
        "assets/restricted-rules.json",
        "assets/release-rules.json",
    ];
    let mut found = BTreeSet::new();
    collect_files(skill, skill, &mut found);
    for rel in expected {
        assert!(found.remove(rel), "missing skill file {rel}");
        verify_skill_file(&skill.join(rel), rel, pyc_dir.path());
    }
    assert!(found.is_empty(), "untested files in skill dir: {found:?}");
}

fn collect_files(root: &Path, current: &Path, out: &mut BTreeSet<String>) {
    for entry in fs::read_dir(current).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else {
            let rel = path.strip_prefix(root).unwrap().to_str().unwrap();
            out.insert(rel.into());
        }
    }
}

fn verify_skill_file(path: &Path, rel: &str, pyc_dir: &Path) {
    let text = fs::read_to_string(path).unwrap();
    assert!(!text.contains("/home/gem"), "{rel} contains personal path");
    if rel.ends_with(".json") {
        let _: serde_json::Value = serde_json::from_str(&text).unwrap();
    }
    if rel.ends_with(".py") {
        let cfile = pyc_dir.join(format!("{}.pyc", rel.replace('/', "_")));
        let status = Command::new("python3")
            .args([
                "-B",
                "-c",
                "import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)",
            ])
            .arg(path)
            .arg(cfile)
            .status()
            .unwrap();
        assert!(status.success(), "py_compile failed for {rel}");
    }
}

#[test]
fn top_level_and_subcommand_help_succeed_and_list_commands() {
    for flag in ["--help", "-h"] {
        let output = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
            .arg(flag)
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag} failed");
        let stdout = String::from_utf8_lossy(&output.stdout);
        for cmd in [
            "launch",
            "inspect",
            "stop",
            "team",
            "message",
            "receive",
            "escalation",
            "feedback",
            "issue",
            "app-target",
            "tool-policy",
            "--version",
        ] {
            assert!(stdout.contains(cmd), "help missing {cmd}: {stdout}");
        }
        engine::cli(&[flag.into()]).unwrap();
    }
    let team_help = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["team", "--help"])
        .output()
        .unwrap();
    assert!(team_help.status.success());
    let team_stdout = String::from_utf8_lossy(&team_help.stdout);
    assert!(
        team_stdout.contains("status TEAM_DIR [--compact|--json]"),
        "{team_stdout}"
    );
    assert!(
        team_stdout.contains("bind TEAM_DIR (WORKER|--all)"),
        "{team_stdout}"
    );
    assert!(
        team_stdout.contains("rotate TEAM_DIR WORKER [--compact|--json]"),
        "{team_stdout}"
    );
    assert!(
        team_stdout.contains("allow-rule TEAM_DIR ROLE [--skip-source] -- ARGV..."),
        "{team_stdout}"
    );
    let feedback_help = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["feedback", "--help"])
        .output()
        .unwrap();
    assert!(feedback_help.status.success());
    let feedback_stdout = String::from_utf8_lossy(&feedback_help.stdout);
    assert!(
        feedback_stdout.contains("show REGISTRY INSTANCE [--summary]"),
        "{feedback_stdout}"
    );
    assert!(
        feedback_stdout.contains("repair REGISTRY INSTANCE"),
        "{feedback_stdout}"
    );
    let message_help = Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(["message", "--help"])
        .output()
        .unwrap();
    assert!(message_help.status.success());
    let message_stdout = String::from_utf8_lossy(&message_help.stdout);
    assert!(
        message_stdout.contains("send [--compact|--json] BINDING (MESSAGE|-)"),
        "{message_stdout}"
    );
    assert!(
        message_stdout.contains("query [--compact|--json] [--] BINDING MESSAGE_ID"),
        "{message_stdout}"
    );
    assert!(
        message_stdout.contains("reconcile [--compact|--json] [--] BINDING MESSAGE_ID"),
        "{message_stdout}"
    );
    for sub in [
        "team",
        "message",
        "receive",
        "escalation",
        "feedback",
        "issue",
        "app-target",
        "tool-policy",
    ] {
        for flag in ["--help", "-h"] {
            engine::cli(&[sub.into(), flag.into()]).unwrap();
        }
    }
    assert!(engine::cli(&[]).is_err());
    assert!(engine::cli(&["unknown-subcommand".into()]).is_err());
}

struct ScriptEnv {
    prepare: std::path::PathBuf,
    disband: std::path::PathBuf,
    crewmoor: std::path::PathBuf,
    checker: std::path::PathBuf,
    codex_store: std::path::PathBuf,
}

impl ScriptEnv {
    fn new(root: &Path) -> Self {
        let (crewmoor, checker) = write_script_mocks(root);
        let codex_store = root.join("codex-store");
        fs::create_dir(&codex_store).unwrap();
        let scripts =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/crewmoor-issue-team/scripts");
        Self {
            prepare: scripts.join("batch-prepare.py"),
            disband: scripts.join("batch-disband.py"),
            crewmoor,
            checker,
            codex_store,
        }
    }
    fn run_prepare(
        &self,
        repo: &Path,
        state_root: &Path,
        issue_json: &Path,
        batch: &str,
        branch: &str,
        profile: &str,
    ) -> std::process::Output {
        Command::new("python3")
            .arg("-B")
            .arg(&self.prepare)
            .args(["--repo", repo.to_str().unwrap()])
            .args(["--issue", "122", "--batch", batch, "--branch", branch])
            .args(["--profile", profile, "--runtime", "core"])
            .args(["--allow", "cargo test --locked --test team"])
            .args(["--crewmoor", self.crewmoor.to_str().unwrap()])
            .args(["--checker", self.checker.to_str().unwrap()])
            .args(["--codex-store", self.codex_store.to_str().unwrap()])
            .args(["--state-root", state_root.to_str().unwrap()])
            .args(["--issue-json-file", issue_json.to_str().unwrap()])
            .args(["--date", "2026-12-18"])
            .env("HC_TERMINAL_ID", "t69")
            .output()
            .unwrap()
    }
    fn run_disband(
        &self,
        team_dir: &Path,
        batch_dir: &Path,
        envs: &[(&str, &str)],
    ) -> std::process::Output {
        let mut cmd = Command::new("python3");
        cmd.arg("-B")
            .arg(&self.disband)
            .arg(team_dir)
            .arg(batch_dir)
            .args(["--crewmoor", self.crewmoor.to_str().unwrap()])
            .args(["--checker", self.checker.to_str().unwrap()]);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }
}

#[test]
fn batch_prepare_and_disband_scripts_prepare_reject_dirty_and_clean_disband() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_temp_repo(tmp.path());
    let env = ScriptEnv::new(tmp.path());
    let stop_log = tmp.path().join("stop.log");
    let issue_json = write_issue_json(tmp.path(), 122);
    let state_root = tmp.path().join("state");

    let prep_out = env.run_prepare(
        &repo,
        &state_root,
        &issue_json,
        "test122",
        "feat/issue-122",
        "full",
    );
    assert!(
        prep_out.status.success(),
        "{}",
        String::from_utf8_lossy(&prep_out.stderr)
    );
    let manifest: serde_json::Value = serde_json::from_slice(&prep_out.stdout).unwrap();
    let batch_dir = Path::new(manifest["batch_dir"].as_str().unwrap());
    assert_prepared_batch(&manifest, batch_dir);

    let team_dir = seed_mock_team_dir(&state_root, batch_dir, &env.codex_store, "test122");
    assert_disband_rejects_ownership_and_missing(
        &env,
        &team_dir,
        batch_dir,
        &state_root,
        &stop_log,
    );
    assert_disband_rejects_target_alias_and_foreign_hook(
        &env,
        &team_dir,
        batch_dir,
        tmp.path(),
        &stop_log,
    );
    assert_disband_rejects_dirty(&env, &team_dir, batch_dir, &stop_log);
    assert_disband_rejects_modified_hook(&env, &team_dir, batch_dir, &stop_log);
    assert_disband_rejects_feedback_failure(&env, &team_dir, batch_dir);

    // Ensure batch-disband.py stays compatible when archived rotations exist under a worker role.
    fs::create_dir_all(team_dir.join("roles/audit/rotations/1/launch")).unwrap();
    fs::write(
        team_dir.join("roles/audit/rotations/1/context.json"),
        r#"{"instance":"inst-0"}"#,
    )
    .unwrap();
    let clean = env.run_disband(
        &team_dir,
        batch_dir,
        &[("MOCK_FEEDBACK_MODE", "context_registration")],
    );
    assert!(
        clean.status.success(),
        "{}",
        String::from_utf8_lossy(&clean.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&clean.stdout).unwrap();
    assert_eq!(summary["disbanded"], true);
    assert_eq!(summary["codex_store_checks"][0]["status"], "ended");
    assert_eq!(summary["codex_store_checks"][0]["session"], "codex-reg-1");
    assert!(!batch_dir.join("worktrees").exists());
    assert!(!batch_dir.join("targets").exists());
    assert!(batch_dir.join("brief.md").is_file());
    assert!(batch_dir.join("issues/122.md").is_file());
}

#[test]
fn batch_prepare_checks_hooks_symlinks_upstream_sync_issue_number_and_profiles() {
    let tmp = tempfile::tempdir().unwrap();
    let env = ScriptEnv::new(tmp.path());
    assert_prepare_rejects_behind_upstream(&env, tmp.path());
    assert_prepare_hook_edge_cases(&env, tmp.path());
    assert_prepare_profiles_and_issue_mismatch(&env, tmp.path());
}

fn write_issue_json(root: &Path, number: u32) -> std::path::PathBuf {
    let issue_json = root.join(format!("issue-{number}.json"));
    fs::write(
        &issue_json,
        serde_json::json!({
            "number": number,
            "title": "Streamline workflow",
            "body": "Details",
            "url": format!("https://example.invalid/{number}"),
            "state": "OPEN",
            "comments": []
        })
        .to_string(),
    )
    .unwrap();
    issue_json
}

fn git_ok(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed in {}", dir.display());
}

fn init_temp_repo(root: &Path) -> std::path::PathBuf {
    let repo = root.join("crewmoor");
    fs::create_dir(&repo).unwrap();
    git_ok(&repo, &["init", "-q"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    git_ok(&repo, &["config", "user.email", "test@example.invalid"]);
    fs::write(repo.join("README.md"), "# test\n").unwrap();
    git_ok(&repo, &["add", "README.md"]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

fn write_script_mocks(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let crewmoor = root.join("mock-crewmoor.py");
    fs::write(
        &crewmoor,
        r#"#!/usr/bin/env python3
import json, os, pathlib, shutil, sys
args = sys.argv[1:]
if args[:2] == ["app-target", "generate"]:
    out = pathlib.Path(args[args.index("--output") + 1])
    sock = args[args.index("--socket") + 1] if "--socket" in args else ""
    out.write_text(f'session = "default"\nsocket = "{sock}"\n', encoding="utf-8")
elif args[:2] == ["team", "generate"]:
    if os.environ.get("MOCK_FAIL_GENERATE") == "1":
        sys.stderr.write("simulated team generate failure\n")
        sys.exit(1)
    out = pathlib.Path(args[args.index("--output") + 1])
    shutil.copyfile(args[2], out)
elif args[:2] == ["team", "stop"]:
    log = os.environ.get("MOCK_STOP_LOG")
    if log:
        with open(log, "a", encoding="utf-8") as fh:
            fh.write(args[2] + "\n")
    print(json.dumps({"team_dir": args[2], "roles": []}))
elif args[:2] == ["feedback", "show"]:
    mode = os.environ.get("MOCK_FEEDBACK_MODE", "event")
    if mode == "fail":
        sys.stderr.write("simulated journal lock timeout\n")
        sys.exit(1)
    if mode == "context_registration":
        print(json.dumps({"context": {"registration": {"native_session_id": "codex-reg-1"}}, "events": []}))
    elif mode == "rejected_first":
        print(json.dumps({
            "events": [
                {"source": "session-rejected", "event": "SessionStart", "native_session_id": "foreign-ses"},
                {"source": "native-hook", "event": "SessionStart", "native_session_id": "codex-ses-1"},
            ]
        }))
    else:
        print(json.dumps({"native_session": "codex-ses-1", "events": [{"source": "native-hook", "event": "SessionStart", "native_session_id": "codex-ses-1"}]}))
else:
    sys.exit(1)
"#,
    )
    .unwrap();
    fs::set_permissions(&crewmoor, fs::Permissions::from_mode(0o755)).unwrap();

    let checker = root.join("mock-checker.py");
    fs::write(
        &checker,
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys
args = sys.argv[1:]
mode = args[0]
if mode == "validate":
    json.loads(pathlib.Path(args[1]).read_text(encoding="utf-8"))
elif mode == "antigravity-hook":
    ev = json.loads(sys.stdin.read())
    rules = json.loads(pathlib.Path(os.environ["TOOL_RULE_HOOK_RULES"]).read_text(encoding="utf-8"))
    cmd = ev["toolCall"]["args"]["CommandLine"].split()
    matched = any(cmd[:len(e["argv"])] == e["argv"] for e in rules["entries"])
    print(json.dumps({"decision": "deny"} if matched else {}))
elif mode == "hook":
    ev = json.loads(sys.stdin.read())
    rules = json.loads(pathlib.Path(os.environ["TOOL_RULE_HOOK_RULES"]).read_text(encoding="utf-8"))
    cmd = ev["tool_input"]["command"].split()
    matched = any(cmd[:len(e["argv"])] == e["argv"] for e in rules["entries"])
    print(json.dumps({"hookSpecificOutput": {"permissionDecision": "deny"}} if matched else {}))
elif mode == "codex-session-show":
    req = json.loads(sys.stdin.read())
    print(json.dumps({"scope": req["scope"], "session": req["session"], "revision": 2, "ended": True, "rules": "/r"}))
else:
    sys.exit(1)
"#,
    )
    .unwrap();
    fs::set_permissions(&checker, fs::Permissions::from_mode(0o755)).unwrap();
    (crewmoor, checker)
}

fn assert_prepared_batch(manifest: &serde_json::Value, batch_dir: &Path) {
    assert_eq!(manifest["profile"], "full");
    assert_eq!(manifest["contact"]["terminal_id"], "t69");
    assert!(manifest["codex_store"].as_str().is_some());
    assert!(batch_dir.join("issues/122.md").is_file());
    assert!(batch_dir.join("config/app-target.toml").is_file());
    assert!(batch_dir.join("config/team.toml").is_file());
    let dev_rules: serde_json::Value =
        serde_json::from_slice(&fs::read(batch_dir.join("rules/dev.json")).unwrap()).unwrap();
    let entries = dev_rules["entries"].as_array().unwrap();
    assert!(!entries.iter().any(|e| e["argv"][0] == "npm"));
    assert!(entries.iter().any(|e| {
        e["argv"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("verify"))
    }));
    assert_eq!(
        dev_rules["allow"][0],
        serde_json::json!(["cargo", "test", "--locked", "--test", "team"])
    );
    let template = fs::read_to_string(batch_dir.join("config/team-template.toml")).unwrap();
    assert!(template.contains("session_store ="));
    assert!(template.contains("改动范围 CRAP 校验"));
    assert!(template.contains("NotificationTimeoutSeconds"));
    // Codex audit role must not receive Antigravity-only tool restriction text.
    let audit_section = template.split("role = \"audit\"").nth(1).unwrap();
    let audit_prompt_line = audit_section
        .lines()
        .find(|line| line.starts_with("initial_prompt = "))
        .unwrap();
    assert!(
        !audit_prompt_line.contains("invoke_subagent"),
        "Codex audit prompt should not contain Antigravity-only restriction: {audit_prompt_line}"
    );
    assert!(batch_dir.join("worktrees/dev/.agents/hooks.json").is_file());
    let brief = fs::read_to_string(batch_dir.join("brief.md")).unwrap();
    assert!(brief.contains("开发交接必验 CRAP"));
    assert!(brief.contains("防无声卡死双端规程"));
    assert!(brief.contains("不会被终端消息或 `CM-` 票据自动取消"));
    assert!(brief.contains("message send --compact \"$BINDING\" -"));
    assert!(brief.contains("强制卡点 1"));
    assert!(brief.contains("强制卡点 2"));
}

fn seed_mock_team_dir(
    state_root: &Path,
    batch_dir: &Path,
    codex_store: &Path,
    team_name: &str,
) -> std::path::PathBuf {
    let team_dir = state_root.join(format!("teams/{team_name}"));
    fs::create_dir_all(team_dir.join("roles/audit/launch")).unwrap();
    fs::write(
        team_dir.join("team.json"),
        serde_json::json!({
            "team": team_name,
            "feedback_registry": state_root.join("feedback"),
            "roles": [
                {"role": "dispatcher", "agent": "antigravity", "cwd": batch_dir.join("worktrees/dispatcher")},
                {"role": "dev", "agent": "antigravity", "cwd": batch_dir.join("worktrees/dev")},
                {"role": "audit", "agent": "codex", "cwd": batch_dir.join("worktrees/audit")},
                {"role": "release", "agent": "antigravity", "cwd": batch_dir.join("worktrees/release")}
            ]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/audit/context.json"),
        r#"{"instance":"inst-1"}"#,
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/audit/launch/record.json"),
        serde_json::json!({"config": {"tool_guard": {"session_store": codex_store}}}).to_string(),
    )
    .unwrap();
    team_dir
}

fn assert_disband_rejects_ownership_and_missing(
    env: &ScriptEnv,
    team_dir: &Path,
    batch_dir: &Path,
    state_root: &Path,
    stop_log: &Path,
) {
    let envs = [("MOCK_STOP_LOG", stop_log.to_str().unwrap())];
    let missing_batch = state_root.join("batches/nonexistent");
    let out1 = env.run_disband(team_dir, &missing_batch, &envs);
    assert!(!out1.status.success());
    assert!(String::from_utf8_lossy(&out1.stderr).contains("missing batch-meta.json"));
    assert!(!stop_log.exists());

    let wrong_team = seed_mock_team_dir(state_root, batch_dir, &env.codex_store, "other-team");
    let out2 = env.run_disband(&wrong_team, batch_dir, &envs);
    assert!(!out2.status.success());
    assert!(String::from_utf8_lossy(&out2.stderr).contains("team/batch mismatch"));
    assert!(!stop_log.exists());

    let target_release = batch_dir.join("targets/release");
    fs::remove_dir(&target_release).unwrap();
    let out3 = env.run_disband(team_dir, batch_dir, &envs);
    assert!(!out3.status.success());
    assert!(String::from_utf8_lossy(&out3.stderr).contains("missing target directory"));
    assert!(!stop_log.exists());
    fs::create_dir(&target_release).unwrap();
}

fn assert_disband_rejects_target_alias_and_foreign_hook(
    env: &ScriptEnv,
    team_dir: &Path,
    batch_dir: &Path,
    root: &Path,
    stop_log: &Path,
) {
    let envs = [("MOCK_STOP_LOG", stop_log.to_str().unwrap())];
    let meta_path = batch_dir.join("config/batch-meta.json");
    let orig_meta = fs::read_to_string(&meta_path).unwrap();

    // 1. Alias targets.release -> targets/dev while real targets/release/artifact.o exists.
    let release_artifact = batch_dir.join("targets/release/artifact.o");
    fs::write(&release_artifact, "leftover").unwrap();
    let mut aliased: serde_json::Value = serde_json::from_str(&orig_meta).unwrap();
    aliased["targets"]["release"] = aliased["targets"]["dev"].clone();
    fs::write(&meta_path, serde_json::to_string_pretty(&aliased).unwrap()).unwrap();
    let out1 = env.run_disband(team_dir, batch_dir, &envs);
    assert!(!out1.status.success());
    assert!(
        String::from_utf8_lossy(&out1.stderr).contains("target path for role release must equal")
    );
    assert!(!stop_log.exists());
    assert!(release_artifact.is_file());
    assert!(batch_dir.join("worktrees/dev").is_dir());
    fs::remove_file(&release_artifact).unwrap();
    fs::write(&meta_path, &orig_meta).unwrap();

    // 2. Foreign batch's complete created hook record mixed into hook_records.
    let foreign_wt = root.join("foreign-batch/worktrees/dev");
    let foreign_hook = foreign_wt.join(".agents/hooks.json");
    fs::create_dir_all(foreign_hook.parent().unwrap()).unwrap();
    let foreign_content = "{\"crewmoor-tool-rule-hook-v1\":{}}\n";
    fs::write(&foreign_hook, foreign_content).unwrap();
    let mut mixed: serde_json::Value = serde_json::from_str(&orig_meta).unwrap();
    mixed["hook_records"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "action": "created",
            "worktree": foreign_wt,
            "hooks_path": foreign_hook,
            "created_dir": true,
            "created_file": true,
            "block_key": "crewmoor-tool-rule-hook-v1",
            "original_content": null,
            "written_content": foreign_content,
            "added_exclude": false,
            "exclude_path": "",
            "exclude_entry": ".agents/hooks.json"
        }));
    fs::write(&meta_path, serde_json::to_string_pretty(&mixed).unwrap()).unwrap();
    let out2 = env.run_disband(team_dir, batch_dir, &envs);
    assert!(!out2.status.success());
    assert!(String::from_utf8_lossy(&out2.stderr).contains("not an approved batch worktree"));
    assert!(!stop_log.exists());
    assert!(foreign_hook.is_file());
    assert!(batch_dir.join("worktrees/dev").is_dir());
    fs::write(&meta_path, &orig_meta).unwrap();

    // 3. Replacing batch_dir/targets with a symlink to external targets (with 4 empty role dirs)
    // must be rejected before team stop, keeping worktrees and all 4 external dirs intact.
    let ext_targets = root.join("external-targets");
    for role in ["dispatcher", "dev", "audit", "release"] {
        fs::create_dir_all(ext_targets.join(role)).unwrap();
    }
    let real_targets = batch_dir.join("targets");
    let backup_targets = root.join("targets-backup");
    fs::rename(&real_targets, &backup_targets).unwrap();
    std::os::unix::fs::symlink(&ext_targets, &real_targets).unwrap();
    let out3 = env.run_disband(team_dir, batch_dir, &envs);
    assert!(!out3.status.success());
    assert!(String::from_utf8_lossy(&out3.stderr).contains("symlink targets root"));
    assert!(!stop_log.exists());
    assert!(batch_dir.join("worktrees/dev").is_dir());
    for role in ["dispatcher", "dev", "audit", "release"] {
        assert!(ext_targets.join(role).is_dir());
    }
    fs::remove_file(&real_targets).unwrap();
    fs::rename(&backup_targets, &real_targets).unwrap();
}

fn assert_disband_rejects_dirty(
    env: &ScriptEnv,
    team_dir: &Path,
    batch_dir: &Path,
    stop_log: &Path,
) {
    let envs = [("MOCK_STOP_LOG", stop_log.to_str().unwrap())];
    let dirty_wt = batch_dir.join("worktrees/dev/dirty.txt");
    fs::write(&dirty_wt, "uncommitted").unwrap();
    let out1 = env.run_disband(team_dir, batch_dir, &envs);
    assert!(!out1.status.success());
    assert!(String::from_utf8_lossy(&out1.stderr).contains("dirty worktree"));
    assert!(!stop_log.exists());
    fs::remove_file(&dirty_wt).unwrap();

    let dirty_target = batch_dir.join("targets/dev/artifact.o");
    fs::write(&dirty_target, "bin").unwrap();
    let out2 = env.run_disband(team_dir, batch_dir, &envs);
    assert!(!out2.status.success());
    assert!(String::from_utf8_lossy(&out2.stderr).contains("non-empty target"));
    assert!(!stop_log.exists());
    fs::remove_file(&dirty_target).unwrap();
}

fn assert_disband_rejects_modified_hook(
    env: &ScriptEnv,
    team_dir: &Path,
    batch_dir: &Path,
    stop_log: &Path,
) {
    let envs = [("MOCK_STOP_LOG", stop_log.to_str().unwrap())];
    let hook_path = batch_dir.join("worktrees/dev/.agents/hooks.json");
    let original = fs::read_to_string(&hook_path).unwrap();
    let mut doc: serde_json::Value = serde_json::from_str(&original).unwrap();
    doc["user-custom-block"] = serde_json::json!({"PreToolUse": []});
    fs::write(&hook_path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();

    let out = env.run_disband(team_dir, batch_dir, &envs);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("modified after preparation"));
    assert!(hook_path.is_file());
    assert!(!stop_log.exists());
    fs::write(&hook_path, original).unwrap();

    // Tampered exclude_path pointing outside git info/exclude must be rejected in preflight.
    let meta_path = batch_dir.join("config/batch-meta.json");
    let orig_meta = fs::read_to_string(&meta_path).unwrap();
    let mut bad_ex: serde_json::Value = serde_json::from_str(&orig_meta).unwrap();
    if let Some(first) = bad_ex["hook_records"]
        .as_array_mut()
        .and_then(|a| a.first_mut())
    {
        first["added_exclude"] = serde_json::json!(true);
        first["exclude_path"] = serde_json::json!(batch_dir.join("brief.md"));
    }
    fs::write(&meta_path, serde_json::to_string_pretty(&bad_ex).unwrap()).unwrap();
    let out_ex = env.run_disband(team_dir, batch_dir, &envs);
    assert!(!out_ex.status.success());
    assert!(
        String::from_utf8_lossy(&out_ex.stderr).contains("does not match git info/exclude"),
        "{}",
        String::from_utf8_lossy(&out_ex.stderr)
    );
    assert!(!stop_log.exists());
    fs::write(&meta_path, &orig_meta).unwrap();
}

fn assert_disband_rejects_feedback_failure(env: &ScriptEnv, team_dir: &Path, batch_dir: &Path) {
    let out = env.run_disband(team_dir, batch_dir, &[("MOCK_FEEDBACK_MODE", "fail")]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("feedback show failed"));
    assert!(batch_dir.join("worktrees/dev/.agents/hooks.json").is_file());
    assert!(batch_dir.join("worktrees/dev").is_dir());
}

fn assert_prepare_rejects_behind_upstream(env: &ScriptEnv, root: &Path) {
    let bare = root.join("origin.git");
    fs::create_dir(&bare).unwrap();
    git_ok(&bare, &["init", "--bare", "-q"]);
    let work = root.join("sync-repo");
    fs::create_dir(&work).unwrap();
    git_ok(&work, &["init", "-q"]);
    git_ok(&work, &["config", "user.name", "Test"]);
    git_ok(&work, &["config", "user.email", "test@example.invalid"]);
    fs::write(work.join("f.txt"), "v1\n").unwrap();
    git_ok(&work, &["add", "f.txt"]);
    git_ok(&work, &["commit", "-q", "-m", "v1"]);
    git_ok(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git_ok(&work, &["push", "-q", "-u", "origin", "HEAD"]);
    fs::write(work.join("f.txt"), "v2\n").unwrap();
    git_ok(&work, &["commit", "-q", "-am", "v2"]);
    git_ok(&work, &["push", "-q", "origin", "HEAD"]);
    git_ok(&work, &["reset", "--hard", "-q", "HEAD~1"]);

    let issue = write_issue_json(root, 122);
    let out = env.run_prepare(
        &work,
        &root.join("sync-state"),
        &issue,
        "sync122",
        "feat/sync-122",
        "full",
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not synchronized with upstream"));
}

fn assert_prepare_hook_edge_cases(env: &ScriptEnv, root: &Path) {
    let issue = write_issue_json(root, 122);
    let eq_repo = root.join("eq-repo");
    fs::create_dir(&eq_repo).unwrap();
    git_ok(&eq_repo, &["init", "-q"]);
    git_ok(&eq_repo, &["config", "user.name", "Test"]);
    git_ok(&eq_repo, &["config", "user.email", "test@example.invalid"]);
    fs::create_dir(eq_repo.join(".agents")).unwrap();
    let eq_text = format!(
        "{{\"crewmoor-tool-rule-hook-v1\":{{\"PreToolUse\":[{{\"matcher\":\"^run_command$\",\"hooks\":[{{\"type\":\"command\",\"command\":\"'{}' antigravity-hook\",\"timeout\":10}}]}}]}}}}\n",
        env.checker.display()
    );
    fs::write(eq_repo.join(".agents/hooks.json"), &eq_text).unwrap();
    git_ok(&eq_repo, &["add", ".agents/hooks.json"]);
    git_ok(&eq_repo, &["commit", "-q", "-m", "eq hook"]);
    let eq_out = env.run_prepare(
        &eq_repo,
        &root.join("eq-state"),
        &issue,
        "eq122",
        "feat/eq-122",
        "local",
    );
    assert!(
        eq_out.status.success(),
        "{}",
        String::from_utf8_lossy(&eq_out.stderr)
    );
    let eq_dev_hook = root.join("eq-state/batches/eq122/worktrees/dev/.agents/hooks.json");
    assert_eq!(fs::read_to_string(eq_dev_hook).unwrap(), eq_text);

    let conflict_text = "{\"crewmoor-tool-rule-hook-v1\":{\"PreToolUse\":[]}}\n";
    fs::write(eq_repo.join(".agents/hooks.json"), conflict_text).unwrap();
    git_ok(&eq_repo, &["commit", "-q", "-am", "conflict hook"]);
    let conflict_out = env.run_prepare(
        &eq_repo,
        &root.join("cf-state"),
        &issue,
        "cf122",
        "feat/cf-122",
        "local",
    );
    assert!(!conflict_out.status.success());
    assert!(String::from_utf8_lossy(&conflict_out.stderr).contains("conflicting"));

    let sym_repo = root.join("sym-repo");
    fs::create_dir(&sym_repo).unwrap();
    git_ok(&sym_repo, &["init", "-q"]);
    git_ok(&sym_repo, &["config", "user.name", "Test"]);
    git_ok(&sym_repo, &["config", "user.email", "test@example.invalid"]);
    fs::create_dir(sym_repo.join(".agents")).unwrap();
    let outside = root.join("outside.json");
    fs::write(&outside, "{}").unwrap();
    std::os::unix::fs::symlink(&outside, sym_repo.join(".agents/hooks.json")).unwrap();
    git_ok(&sym_repo, &["add", ".agents/hooks.json"]);
    git_ok(&sym_repo, &["commit", "-q", "-m", "symlink hook"]);
    let sym_out = env.run_prepare(
        &sym_repo,
        &root.join("sym-state"),
        &issue,
        "sym122",
        "feat/sym-122",
        "local",
    );
    assert!(!sym_out.status.success());
    assert!(String::from_utf8_lossy(&sym_out.stderr).contains("symlink"));
    assert_eq!(fs::read_to_string(&outside).unwrap(), "{}");

    let fail_repo = root.join("fail-gen-repo");
    fs::create_dir(&fail_repo).unwrap();
    git_ok(&fail_repo, &["init", "-q"]);
    git_ok(&fail_repo, &["config", "user.name", "Test"]);
    git_ok(
        &fail_repo,
        &["config", "user.email", "test@example.invalid"],
    );
    fs::write(fail_repo.join("a.txt"), "a\n").unwrap();
    git_ok(&fail_repo, &["add", "a.txt"]);
    git_ok(&fail_repo, &["commit", "-q", "-m", "init"]);
    let fail_out = Command::new("python3")
        .arg("-B")
        .arg(&env.prepare)
        .args(["--repo", fail_repo.to_str().unwrap()])
        .args([
            "--issue",
            "122",
            "--batch",
            "fg122",
            "--branch",
            "feat/fg-122",
        ])
        .args(["--profile", "local", "--runtime", "core"])
        .args(["--crewmoor", env.crewmoor.to_str().unwrap()])
        .args(["--checker", env.checker.to_str().unwrap()])
        .args(["--codex-store", env.codex_store.to_str().unwrap()])
        .args(["--state-root", root.join("fg-state").to_str().unwrap()])
        .args(["--issue-json-file", issue.to_str().unwrap()])
        .env("MOCK_FAIL_GENERATE", "1")
        .output()
        .unwrap();
    assert!(!fail_out.status.success());
    let partial_meta: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join("fg-state/batches/fg122/config/batch-meta.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(partial_meta["status"], "rolled_back");
    assert!(!root.join("fg-state/batches/fg122/worktrees/dev").exists());
    let br_out = Command::new("git")
        .args([
            "-C",
            fail_repo.to_str().unwrap(),
            "branch",
            "--list",
            "feat/fg-122",
        ])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&br_out.stdout).trim().is_empty());
    let ex_text = fs::read_to_string(fail_repo.join(".git/info/exclude")).unwrap_or_default();
    assert!(!ex_text.lines().any(|line| line == ".agents/hooks.json"));

    // Non-default HC_TERMINAL_SOCKET must flow into app-target generate --socket and command_hint,
    // and {{ROLE_CWD}} placeholders in extra_entries/extra_allow must be substituted.
    fs::create_dir_all(fail_repo.join(".crewmoor")).unwrap();
    fs::write(
        fail_repo.join(".crewmoor/project.json"),
        serde_json::json!({
            "restricted_rules_overrides": {
                "extra_entries": [{"argv": ["{{ROLE_CWD}}/scripts/deny.sh"], "label": "deny"}],
                "extra_allow": [["{{ROLE_CWD}}/scripts/deny.sh", "--safe"]]
            }
        })
        .to_string(),
    )
    .unwrap();
    git_ok(&fail_repo, &["add", ".crewmoor/project.json"]);
    git_ok(&fail_repo, &["commit", "-q", "-m", "project contract"]);
    let custom_sock = "/run/user/9999/herdr-core/custom.sock";
    let ok_out = Command::new("python3")
        .arg("-B")
        .arg(&env.prepare)
        .args(["--repo", fail_repo.to_str().unwrap()])
        .args([
            "--issue",
            "122",
            "--batch",
            "sk122",
            "--branch",
            "feat/sk-122",
        ])
        .args(["--profile", "local", "--runtime", "core"])
        .args(["--crewmoor", env.crewmoor.to_str().unwrap()])
        .args(["--checker", env.checker.to_str().unwrap()])
        .args(["--codex-store", env.codex_store.to_str().unwrap()])
        .args(["--state-root", root.join("sk-state").to_str().unwrap()])
        .args(["--issue-json-file", issue.to_str().unwrap()])
        .env("HC_TERMINAL_ID", "t99")
        .env("HC_TERMINAL_SOCKET", custom_sock)
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "{}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let sk_manifest: serde_json::Value = serde_json::from_slice(&ok_out.stdout).unwrap();
    assert!(
        sk_manifest["contact"]["command_hint"]
            .as_str()
            .unwrap()
            .contains(custom_sock)
    );
    let app_target_text =
        fs::read_to_string(root.join("sk-state/batches/sk122/config/app-target.toml")).unwrap();
    assert!(app_target_text.contains(custom_sock), "{app_target_text}");
    let dev_rules_text =
        fs::read_to_string(root.join("sk-state/batches/sk122/rules/dev.json")).unwrap();
    assert!(!dev_rules_text.contains("{{ROLE_CWD}}"), "{dev_rules_text}");
    assert!(dev_rules_text.contains("worktrees/dev/scripts/deny.sh"));
}

fn assert_prepare_profiles_and_issue_mismatch(env: &ScriptEnv, root: &Path) {
    let repo = root.join("prof-repo");
    fs::create_dir(&repo).unwrap();
    git_ok(&repo, &["init", "-q"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    git_ok(&repo, &["config", "user.email", "test@example.invalid"]);
    fs::write(repo.join("README.md"), "# p\n").unwrap();
    git_ok(&repo, &["add", "README.md"]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);

    let wrong_issue = write_issue_json(root, 999);
    let bad = env.run_prepare(
        &repo,
        &root.join("bad-issue-state"),
        &wrong_issue,
        "bad122",
        "feat/bad-122",
        "pr",
    );
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("does not match requested --issue"));

    let ok_issue = write_issue_json(root, 122);
    let pr_out = env.run_prepare(
        &repo,
        &root.join("pr-state"),
        &ok_issue,
        "pr122",
        "feat/pr-122",
        "pr",
    );
    assert!(
        pr_out.status.success(),
        "{}",
        String::from_utf8_lossy(&pr_out.stderr)
    );
    let pr_brief = fs::read_to_string(root.join("pr-state/batches/pr122/brief.md")).unwrap();
    assert!(pr_brief.contains("强制卡点 1"));
    assert!(!pr_brief.contains("强制卡点 2"));
    assert!(pr_brief.contains("本档位为 `pr`"));

    // Omitted/null issue number in --issue-json-file falls back to --issue (never issues/None.md).
    let null_num_issue = root.join("issue-null-num.json");
    fs::write(
        &null_num_issue,
        r#"{"number":null,"title":"Null number fallback","body":"Body","url":"https://example.invalid/122","state":"OPEN","comments":[]}"#,
    )
    .unwrap();
    let local_out = env.run_prepare(
        &repo,
        &root.join("nullnum-state"),
        &null_num_issue,
        "nn122",
        "feat/nn-122",
        "local",
    );
    assert!(
        local_out.status.success(),
        "{}",
        String::from_utf8_lossy(&local_out.stderr)
    );
    let nn_brief = fs::read_to_string(root.join("nullnum-state/batches/nn122/brief.md")).unwrap();
    assert!(nn_brief.contains("issues/122.md"));
    assert!(!nn_brief.contains("issues/None.md"));
}

#[test]
fn team_status_script_delegates_without_screen_scraping_and_preserves_exit_code() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples/crewmoor-issue-team/scripts/team-status.py");
    let source = fs::read_to_string(&script).unwrap();
    assert!(!source.contains("\"hc\", \"read\""), "must not run hc read");
    assert!(!source.contains("hc ls"), "must not scrape via hc ls");
    assert!(
        !source.contains("trust_prompt"),
        "must not scrape trust prompts"
    );
    assert!(
        !source.contains("/home/gem"),
        "must not hardcode personal paths"
    );

    let tmp = tempfile::tempdir().unwrap();
    let (team_dir, reg_dir, lead_inst) = seed_status_script_team(tmp.path());
    assert_status_script_outputs(&script, &team_dir);
    assert_status_script_propagates_corrupt_exit(&script, &team_dir, &reg_dir, &lead_inst);
}

fn seed_status_script_team(root: &Path) -> (std::path::PathBuf, std::path::PathBuf, String) {
    let base = root.canonicalize().unwrap();
    let reg = base.join("registry");
    let team_dir = base.join("teams/script-team");
    fs::create_dir_all(team_dir.join("roles/lead")).unwrap();
    fs::create_dir_all(team_dir.join("roles/worker")).unwrap();
    let lead_ctx = feedback::register(
        &reg,
        feedback::Registration {
            team: "script-team".into(),
            role: "lead".into(),
            task: "issue-125".into(),
            cwd: base.clone(),
            agent: crewmoor::config::AgentKind::Claude,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some("lead-s1".into()),
        },
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/lead/context.json"),
        serde_json::to_vec_pretty(&lead_ctx).unwrap(),
    )
    .unwrap();
    let team_doc = serde_json::json!({
        "team": "script-team",
        "task": "issue-125",
        "runtime": "tui",
        "runtime_binary": "/bin/true",
        "runtime_version": "herdr 0.9.5",
        "host": { "socket": base.join("herdr.sock"), "server_version": "0.9.5" },
        "app_target": null,
        "feedback_registry": reg,
        "evidence": "synthetic",
        "dispatcher": "lead",
        "roles": [
            { "role": "lead", "cwd": base, "agent": "claude", "agent_executable": "/bin/true" },
            { "role": "worker", "cwd": base, "agent": "codex", "agent_executable": "/bin/true" }
        ]
    });
    fs::write(
        team_dir.join("team.json"),
        serde_json::to_vec_pretty(&team_doc).unwrap(),
    )
    .unwrap();
    (team_dir, reg, lead_ctx.instance)
}

fn run_team_status_script(script: &Path, team_dir: &Path, extra: &[&str]) -> std::process::Output {
    Command::new("python3")
        .arg("-B")
        .arg(script)
        .arg(team_dir)
        .args(["--crewmoor", env!("CARGO_BIN_EXE_crewmoor")])
        .args(extra)
        .output()
        .unwrap()
}

fn assert_status_script_outputs(script: &Path, team_dir: &Path) {
    let table_out = run_team_status_script(script, team_dir, &[]);
    assert!(
        table_out.status.success(),
        "{}",
        String::from_utf8_lossy(&table_out.stderr)
    );
    let table = String::from_utf8_lossy(&table_out.stdout);
    assert!(table.contains("ROLE"), "{table}");
    assert!(table.contains("CONTEXT"), "{table}");
    assert!(table.contains("ctx=unknown"), "{table}");
    assert!(table.contains("lead"), "{table}");
    assert!(table.contains("lead-s1"), "{table}");

    let json_out = run_team_status_script(script, team_dir, &["--json"]);
    assert!(json_out.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(doc["team"], "script-team");
    assert_eq!(doc["incomplete"], false);

    let compact_out = run_team_status_script(script, team_dir, &["--compact"]);
    assert!(compact_out.status.success());
    let compact = String::from_utf8_lossy(&compact_out.stdout);
    assert_eq!(compact.lines().count(), 2, "{compact}");
}

fn assert_status_script_propagates_corrupt_exit(
    script: &Path,
    team_dir: &Path,
    reg_dir: &Path,
    lead_inst: &str,
) {
    let journal = reg_dir.join(format!("instances/{lead_inst}/events.jsonl"));
    fs::write(&journal, b"{\"broken\":1}\n").unwrap();
    let table_bad = run_team_status_script(script, team_dir, &[]);
    assert!(!table_bad.status.success());
    let table = String::from_utf8_lossy(&table_bad.stdout);
    assert!(table.contains("lead"), "{table}");
    let json_bad = run_team_status_script(script, team_dir, &["--json"]);
    assert!(!json_bad.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&json_bad.stdout).unwrap();
    assert_eq!(doc["incomplete"], true);
}
