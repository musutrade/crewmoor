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
    for rel in [
        "SKILL.md",
        "scripts/team-status.py",
        "references/roles.json",
        "references/tool-policy.md",
        "references/troubleshooting.md",
        "assets/restricted-rules.json",
        "assets/release-rules.json",
    ] {
        let text = fs::read_to_string(skill.join(rel)).unwrap();
        assert!(!text.contains("/home/gem"), "{rel} contains personal path");
        if rel.ends_with(".json") {
            let _: serde_json::Value = serde_json::from_str(&text).unwrap();
        }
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
