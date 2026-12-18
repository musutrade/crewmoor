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
        config.cwd = dir.clone();
        config.validate().unwrap();
        assert!(seen.remove(name), "missing {name}");
    }
    let target = app::Binding::load(&dir.join("app-target.toml"), &Runtime::Core).unwrap();
    assert_eq!(target.session, "default");
    assert!(seen.remove("app-target.toml"));
    for name in ["team-core.toml", "team-tui.toml"] {
        team::read(&dir.join(name)).unwrap().validate().unwrap();
        assert!(seen.remove(name), "missing {name}");
    }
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
        team_stdout.contains("bind TEAM_DIR (WORKER|--all)"),
        "{team_stdout}"
    );
    assert!(
        team_stdout.contains("allow-rule TEAM_DIR ROLE [--skip-source] -- ARGV..."),
        "{team_stdout}"
    );
    for sub in [
        "team",
        "message",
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

#[test]
fn batch_prepare_and_disband_scripts_prepare_reject_dirty_and_clean_disband() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_temp_repo(tmp.path());
    let (mock_crewmoor, mock_checker) = write_script_mocks(tmp.path());
    let codex_store = tmp.path().join("codex-store");
    fs::create_dir(&codex_store).unwrap();
    let issue_json = tmp.path().join("issue-122.json");
    fs::write(
        &issue_json,
        r#"{"number":122,"title":"Streamline workflow","body":"Details","url":"https://example.invalid/122","state":"OPEN","comments":[]}"#,
    )
    .unwrap();

    let scripts =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/crewmoor-issue-team/scripts");
    let state_root = tmp.path().join("state");
    let prep_out = run_batch_prepare(
        &scripts.join("batch-prepare.py"),
        &repo,
        &state_root,
        &issue_json,
        &mock_crewmoor,
        &mock_checker,
        &codex_store,
    );
    let manifest: serde_json::Value = serde_json::from_slice(&prep_out.stdout).unwrap();
    let batch_dir = Path::new(manifest["batch_dir"].as_str().unwrap());
    assert_prepared_batch(&manifest, batch_dir);

    let team_dir = seed_mock_team_dir(&state_root, &codex_store);
    let disband = scripts.join("batch-disband.py");
    assert_disband_rejects_dirty(
        &disband,
        &team_dir,
        batch_dir,
        &mock_crewmoor,
        &mock_checker,
    );

    let clean = Command::new("python3")
        .arg("-B")
        .arg(&disband)
        .arg(&team_dir)
        .arg(batch_dir)
        .args(["--crewmoor", mock_crewmoor.to_str().unwrap()])
        .args(["--checker", mock_checker.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        clean.status.success(),
        "{}",
        String::from_utf8_lossy(&clean.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&clean.stdout).unwrap();
    assert_eq!(summary["disbanded"], true);
    assert_eq!(summary["codex_store_checks"][0]["status"], "ended");
    assert!(!batch_dir.join("worktrees").exists());
    assert!(!batch_dir.join("targets").exists());
    assert!(batch_dir.join("brief.md").is_file());
    assert!(batch_dir.join("issues/122.md").is_file());
}

fn init_temp_repo(root: &Path) -> std::path::PathBuf {
    let repo = root.join("crewmoor");
    fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.name", "Test"],
        vec!["config", "user.email", "test@example.invalid"],
    ] {
        let status = Command::new("git")
            .current_dir(&repo)
            .args(&args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }
    fs::write(repo.join("README.md"), "# test\n").unwrap();
    for args in [vec!["add", "README.md"], vec!["commit", "-q", "-m", "init"]] {
        let status = Command::new("git")
            .current_dir(&repo)
            .args(&args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }
    repo
}

fn write_script_mocks(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let crewmoor = root.join("mock-crewmoor.py");
    fs::write(
        &crewmoor,
        r#"#!/usr/bin/env python3
import json, pathlib, shutil, sys
args = sys.argv[1:]
if args[:2] == ["app-target", "generate"]:
    out = pathlib.Path(args[args.index("--output") + 1])
    out.write_text('session = "default"\n', encoding="utf-8")
elif args[:2] == ["team", "generate"]:
    out = pathlib.Path(args[args.index("--output") + 1])
    shutil.copyfile(args[2], out)
elif args[:2] == ["team", "stop"]:
    print(json.dumps({"team_dir": args[2], "roles": []}))
elif args[:2] == ["feedback", "show"]:
    print(json.dumps({"events": [{"event": "SessionStart", "native_session_id": "codex-ses-1"}]}))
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

fn run_batch_prepare(
    script: &Path,
    repo: &Path,
    state_root: &Path,
    issue_json: &Path,
    crewmoor: &Path,
    checker: &Path,
    codex_store: &Path,
) -> std::process::Output {
    let out = Command::new("python3")
        .arg("-B")
        .arg(script)
        .args(["--repo", repo.to_str().unwrap()])
        .args([
            "--issue",
            "122",
            "--batch",
            "test122",
            "--branch",
            "feat/issue-122",
        ])
        .args(["--profile", "full", "--runtime", "core"])
        .args(["--allow", "cargo test --locked --test team"])
        .args(["--crewmoor", crewmoor.to_str().unwrap()])
        .args(["--checker", checker.to_str().unwrap()])
        .args(["--codex-store", codex_store.to_str().unwrap()])
        .args(["--state-root", state_root.to_str().unwrap()])
        .args(["--issue-json-file", issue_json.to_str().unwrap()])
        .args(["--date", "2026-12-18"])
        .env("HC_TERMINAL_ID", "t69")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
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
    assert!(batch_dir.join("worktrees/dev/.agents/hooks.json").is_file());
}

fn seed_mock_team_dir(state_root: &Path, codex_store: &Path) -> std::path::PathBuf {
    let team_dir = state_root.join("teams/test122");
    fs::create_dir_all(team_dir.join("roles/audit/launch")).unwrap();
    fs::write(
        team_dir.join("team.json"),
        serde_json::json!({
            "feedback_registry": state_root.join("feedback"),
            "roles": [{"role": "audit", "agent": "codex"}]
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

fn assert_disband_rejects_dirty(
    disband: &Path,
    team_dir: &Path,
    batch_dir: &Path,
    crewmoor: &Path,
    checker: &Path,
) {
    let dirty_wt = batch_dir.join("worktrees/dev/dirty.txt");
    fs::write(&dirty_wt, "uncommitted").unwrap();
    let out1 = Command::new("python3")
        .arg("-B")
        .arg(disband)
        .arg(team_dir)
        .arg(batch_dir)
        .args(["--crewmoor", crewmoor.to_str().unwrap()])
        .args(["--checker", checker.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out1.status.success());
    assert!(String::from_utf8_lossy(&out1.stderr).contains("dirty worktree"));
    assert!(batch_dir.join("worktrees/dev").is_dir());
    fs::remove_file(&dirty_wt).unwrap();

    let dirty_target = batch_dir.join("targets/dev/artifact.o");
    fs::write(&dirty_target, "bin").unwrap();
    let out2 = Command::new("python3")
        .arg("-B")
        .arg(disband)
        .arg(team_dir)
        .arg(batch_dir)
        .args(["--crewmoor", crewmoor.to_str().unwrap()])
        .args(["--checker", checker.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out2.status.success());
    assert!(String::from_utf8_lossy(&out2.stderr).contains("non-empty target"));
    assert!(batch_dir.join("worktrees/dev").is_dir());
    fs::remove_file(&dirty_target).unwrap();
}
