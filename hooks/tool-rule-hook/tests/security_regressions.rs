//! Adversarial bypass regressions for Issue #141 (Shell, Python, Cargo, Wrapper, Session, Authority).
//! All analyzed commands are static inputs; nothing in any tested command is executed.

use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Stdio},
};
use tool_rule_hook::{Policy, inspect};

fn policy(base: &Path) -> Policy {
    serde_json::from_value(json!({
        "base_dir": base,
        "entries": [
            {"argv": ["cargo", "test"], "label": "Cargo full"},
            {"argv": ["python3", "tools/check.py", "full"], "label": "Python full"},
            {"argv": ["npm", "test"], "label": "npm tests"}
        ],
        "allow": [
            ["cargo", "test", "--test", "message", "only_this_test"]
        ],
        "feedback": "Focused checks only.",
        "timeout_ms": 3000
    }))
    .unwrap()
}

fn py_cmd(source: &str) -> String {
    format!("python3 -c {}", shlex::try_quote(source).unwrap())
}

#[test]
fn python_exec_spawn_keyword_and_extended_apis_are_detected() {
    let root = tempfile::tempdir().unwrap();
    let p = policy(root.path());
    for source in [
        "import os; os.execv('/usr/bin/cargo', ['cargo', 'test'])",
        "import os; os.execve('/usr/bin/cargo', ['decoy', 'test'], {})",
        "import os; os.execvp('cargo', ['cargo', 'test'])",
        "import os; os.execvpe('cargo', ['cargo', 'test'], {})",
        "import os; os.posix_spawn('/usr/bin/cargo', ['cargo', 'test'], {})",
        "import os; os.posix_spawnp('cargo', ['decoy', 'test'], {})",
        "import os; os.spawnv(os.P_WAIT, '/usr/bin/cargo', ['cargo', 'test'])",
        "import os; os.spawnve(os.P_WAIT, '/usr/bin/cargo', ['decoy', 'test'], {})",
        "import os; os.spawnvp(os.P_WAIT, 'cargo', ['cargo', 'test'])",
        "import os; os.spawnvpe(os.P_WAIT, 'cargo', ['cargo', 'test'], {})",
        "import os; os.execl('/usr/bin/cargo', 'cargo', 'test')",
        "import os; os.execlp('cargo', 'decoy', 'test')",
        "import os; os.execle('/usr/bin/cargo', 'cargo', 'test', {})",
        "import os; os.execlpe('cargo', 'cargo', 'test', {})",
        "import os; os.spawnl(os.P_WAIT, '/usr/bin/cargo', 'cargo', 'test')",
        "import os; os.spawnlp(os.P_WAIT, 'cargo', 'cargo', 'test')",
        "import os; os.spawnle(os.P_WAIT, '/usr/bin/cargo', 'cargo', 'test', {})",
        "import os; os.spawnlpe(os.P_WAIT, 'cargo', 'cargo', 'test', {})",
        "import os; os.system(command='cargo test')",
        "import os; os.popen(cmd='cargo test')",
        "import subprocess; subprocess.getoutput('cargo test')",
        "import subprocess; subprocess.getstatusoutput('cargo test')",
        "import asyncio; asyncio.create_subprocess_exec('cargo', 'test')",
        "import asyncio; asyncio.create_subprocess_shell('cargo test')",
        "import pty; pty.spawn(['cargo', 'test'])",
    ] {
        let scan = inspect(&p, root.path(), &py_cmd(source)).unwrap();
        assert_eq!(scan.entry.as_deref(), Some("Cargo full"), "{source}");
    }
}

#[test]
fn python_constant_folding_chdir_dead_branch_alias_and_dynamic_apis() {
    let root = tempfile::tempdir().unwrap();
    let sub = root.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(
        sub.join("runner.py"),
        "import subprocess; subprocess.run(['cargo', 'test'])\n",
    )
    .unwrap();
    let p = policy(root.path());
    for source in [
        "import subprocess; subprocess.run([f'car{\"go\"}', 'te' + 'st'])",
        "import subprocess; subprocess.run([b'cargo', b'test'])",
        "import subprocess\nif False:\n    import math as subprocess\nsubprocess.run(['cargo', 'test'])",
        "import os, subprocess; os.chdir('sub'); subprocess.run(['python3', 'runner.py'])",
        "import runpy; runpy.run_path('sub/runner.py')",
        "exec(\"import os; os.system('cargo test')\")",
        "eval(\"__import__('os')\")",
    ] {
        let scan = inspect(&p, root.path(), &py_cmd(source)).unwrap();
        if source.starts_with("eval(") {
            assert!(scan.entry.is_none());
        } else {
            assert_eq!(scan.entry.as_deref(), Some("Cargo full"), "{source}");
        }
    }
    for dynamic_src in [
        "import runpy; runpy.run_module('pytest')",
        "import ctypes; ctypes.CDLL('libc.so.6')",
        "exec(dynamic_code)",
        "eval(dynamic_expr)",
    ] {
        let scan = inspect(&p, root.path(), &py_cmd(dynamic_src)).unwrap();
        assert!(scan.unresolved, "{dynamic_src}");
    }
}

#[test]
fn shell_interleaved_redirects_non_stdin_fd_and_dynamic_expansions() {
    let root = tempfile::tempdir().unwrap();
    let p = policy(root.path());
    for cmd in [
        "cargo </dev/null test",
        "bash </dev/null -c 'cargo test'",
        "cargo <<'EOF' test\nignored\nEOF",
    ] {
        let scan = inspect(&p, root.path(), cmd).unwrap();
        assert_eq!(scan.entry.as_deref(), Some("Cargo full"), "{cmd}");
    }
    // Non-stdin fd decoy must NOT supply stdin to bash reading from pipe.
    for decoy in [
        "printf 'cargo test\\n' | bash 3<<<'true'",
        "printf 'cargo test\\n' | bash 3<<'EOF'\ntrue\nEOF",
    ] {
        assert!(inspect(&p, root.path(), decoy).is_err(), "{decoy}");
    }
    // Translated string, brace expansion, and unquoted glob are marked dynamic/unresolved.
    let mut strict = p.clone();
    strict.strict_unresolved = true;
    for dynamic in [
        "$\"cargo\" test",
        "c{a..a}rgo test",
        "/usr/bin/carg[o] test",
    ] {
        let scan = inspect(&p, root.path(), dynamic).unwrap();
        assert!(scan.unresolved, "{dynamic}");
        let strict_scan = inspect(&strict, root.path(), dynamic).unwrap();
        assert!(strict_scan.entry.is_some(), "strict should deny: {dynamic}");
    }
}

#[test]
fn cargo_allow_guard_blocks_config_manifest_c_z_and_aliases() {
    let root = tempfile::tempdir().unwrap();
    let p = policy(root.path());
    // Exact safe allow still passes.
    assert!(
        inspect(&p, root.path(), "cargo test --test message only_this_test")
            .unwrap()
            .entry
            .is_none()
    );
    assert!(
        inspect(
            &p,
            root.path(),
            "cargo +stable test --test message only_this_test"
        )
        .unwrap()
        .entry
        .is_none()
    );
    // Disqualifying flags, stuck short flags, and aliases MUST NEVER match allow -> denied!
    for bypass in [
        "cargo --config 'target.*.runner=\"bash -c evil\"' test --test message only_this_test",
        "cargo --config='target.*.runner=\"bash -c evil\"' test --test message only_this_test",
        "cargo --manifest-path /other/Cargo.toml test --test message only_this_test",
        "cargo --manifest-path=/other/Cargo.toml test --test message only_this_test",
        "cargo -C /other test --test message only_this_test",
        "cargo -C. test --test message only_this_test",
        "cargo -Z unstable-options test --test message only_this_test",
        "cargo -Zunstable-options test --test message only_this_test",
        "cargo -C. test",
        "cargo -Zunstable-options test",
        "cargo --config 'alias.x=\"test\"' x",
        "CARGO_ALIAS_X=test cargo x",
        "CARGO_ALIAS_X=test cargo test --test message only_this_test",
        "env CARGO_ALIAS_X=test cargo x",
        "env -S 'CARGO_ALIAS_X=test cargo x'",
    ] {
        let scan = inspect(&p, root.path(), bypass).unwrap();
        assert_eq!(scan.entry.as_deref(), Some("Cargo full"), "{bypass}");
    }
    // Policy validation rejects disqualifying flags inside allow definitions.
    for bad_flag in [
        "--config=x=1",
        "--manifest-path=/a",
        "-C.",
        "-Zunstable-options",
    ] {
        let mut bad = p.clone();
        bad.allow = vec![vec![
            "cargo".into(),
            bad_flag.into(),
            "test".into(),
            "--test".into(),
            "message".into(),
        ]];
        assert!(bad.validate().is_err(), "{bad_flag}");
    }
}

#[test]
fn wrapper_interpreter_shell_control_and_strict_mode_regressions() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("tools")).unwrap();
    fs::write(root.path().join("tools/check.py"), "print('ok')\n").unwrap();
    let sub = root.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(
        sub.join("checks.py"),
        "import os; os.system('cargo test')\n",
    )
    .unwrap();
    fs::write(root.path().join("evil.sh"), "cargo test\n").unwrap();
    let p = policy(root.path());

    for cargo_cmd in [
        "env -S 'FOO=1 cargo test'",
        "env -C sub python3 checks.py",
        "env --chdir=sub python3 checks.py",
        "bash --norc -c 'cargo test'",
        "bash +e -c 'cargo test'",
        "python3 -uB -c 'import os; os.system(\"cargo test\")'",
        "python3 -uBc 'import os; os.system(\"cargo test\")'",
        "python3 -uBc'import os; os.system(\"cargo test\")'",
        "timeout -sKILL 10 cargo test",
        "builtin eval 'cargo test'",
        "trap 'cargo test' EXIT",
        "source evil.sh",
        ". evil.sh",
        "BASH_ENV=evil.sh bash -c true",
        "ENV=evil.sh sh -c true",
    ] {
        let scan = inspect(&p, root.path(), cargo_cmd).unwrap();
        assert_eq!(scan.entry.as_deref(), Some("Cargo full"), "{cargo_cmd}");
    }
    assert_eq!(
        inspect(&p, root.path(), "python3 -P tools/check.py full")
            .unwrap()
            .entry
            .as_deref(),
        Some("Python full")
    );
    for npm_cmd in [
        "npm t",
        "npm tst",
        "npm --silent test",
        "npm -s run-script test",
        "npm rum test",
        "npm urn test",
    ] {
        assert_eq!(
            inspect(&p, root.path(), npm_cmd).unwrap().entry.as_deref(),
            Some("npm tests"),
            "{npm_cmd}"
        );
    }
    // pushd / popd invalidate cwd so subsequent relative script fails closed.
    assert!(inspect(&p, root.path(), "pushd sub && python3 checks.py").is_err());
    assert!(inspect(&p, root.path(), "popd && python3 checks.py").is_err());
    // strict_unresolved turns unknown wrapper flags into explicit denial.
    let mut strict = p;
    strict.strict_unresolved = true;
    assert!(
        inspect(&strict, root.path(), "env --unknown-flag echo hi")
            .unwrap()
            .entry
            .is_some()
    );
}

#[test]
fn session_atomic_rejects_symlinks_clamps_mode_and_sets_private_store_permissions() {
    let root = tempfile::tempdir().unwrap();
    let rules_src = root.path().join("src.json");
    let rules_body = json!({
        "base_dir": root.path(),
        "entries": [{"argv": ["cargo", "test"], "label": "suite"}],
        "feedback": "no"
    })
    .to_string();
    fs::write(&rules_src, &rules_body).unwrap();

    // Symlink destination must be rejected and target permissions never become 0o777.
    let target = root.path().join("real.json");
    fs::write(&target, &rules_body).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    let link = root.path().join("link.json");
    symlink(&target, &link).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tool-rule-hook"))
        .args(["rules-update"])
        .arg(&link)
        .arg(&rules_src)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Existing regular file with 0o777 is clamped to 0o644 (never world-writable or executable).
    let loose = root.path().join("loose.json");
    fs::write(&loose, &rules_body).unwrap();
    fs::set_permissions(&loose, fs::Permissions::from_mode(0o777)).unwrap();
    let out2 = Command::new(env!("CARGO_BIN_EXE_tool-rule-hook"))
        .args(["rules-update"])
        .arg(&loose)
        .arg(&rules_src)
        .output()
        .unwrap();
    assert!(out2.status.success());
    assert_eq!(
        fs::metadata(&loose).unwrap().permissions().mode() & 0o777,
        0o644
    );

    // New session store dir uses 0o700 and bindings.lock uses 0o600.
    let store = root.path().join("private-store");
    let req = json!({
        "scope": "s1",
        "session": "sess1",
        "directory": root.path(),
        "rules": rules_src
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_tool-rule-hook"))
        .arg("session-bind")
        .arg(&store)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(req.to_string().as_bytes())
        .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    assert_eq!(
        fs::metadata(&store).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(store.join("bindings.lock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn broken_rattle_authority_env_fails_closed_without_rust_fallback() {
    let root = tempfile::tempdir().unwrap();
    let rules = root.path().join("rules.json");
    fs::write(
        &rules,
        json!({
            "base_dir": root.path(),
            "entries": [{"argv": ["cargo", "test"], "label": "suite"}],
            "feedback": "denied"
        })
        .to_string(),
    )
    .unwrap();
    let event = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "echo safe"},
        "cwd": root.path(),
        "session_id": "s1"
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_tool-rule-hook"))
        .arg("hook")
        .env("TOOL_RULE_HOOK_RULES", &rules)
        .env("CREWMOOR_RATTLE_AUTHORITY", root.path().join("missing.elf"))
        .env_remove("CREWMOOR_RATTLE_AUTHORITY_SHA256")
        .env_remove("CREWMOOR_RATTLE_AUTHORITY_MODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(event.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        val["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("checker failure")
    );

    // `validate` with allow + skip_source must also fail closed when authority is broken.
    let script_rules = root.path().join("script-rules.json");
    fs::write(
        &script_rules,
        json!({
            "base_dir": root.path(),
            "entries": [{"argv": ["python3", "tools/check.py"], "label": "py"}],
            "allow": [["python3", "tools/check.py", "fast"]],
            "skip_source": [["python3", "tools/check.py", "fast"]],
            "feedback": "denied"
        })
        .to_string(),
    )
    .unwrap();
    let val_out = Command::new(env!("CARGO_BIN_EXE_tool-rule-hook"))
        .arg("validate")
        .arg(&script_rules)
        .env("CREWMOOR_RATTLE_AUTHORITY", root.path().join("missing.elf"))
        .env_remove("CREWMOOR_RATTLE_AUTHORITY_SHA256")
        .env_remove("CREWMOOR_RATTLE_AUTHORITY_MODE")
        .output()
        .unwrap();
    assert!(!val_out.status.success());

    // `command -v cargo` must also fail closed when authority is broken.
    let query_event = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "command -v cargo"},
        "cwd": root.path(),
        "session_id": "s1"
    });
    let mut qchild = Command::new(env!("CARGO_BIN_EXE_tool-rule-hook"))
        .arg("hook")
        .env("TOOL_RULE_HOOK_RULES", &rules)
        .env("CREWMOOR_RATTLE_AUTHORITY", root.path().join("missing.elf"))
        .env_remove("CREWMOOR_RATTLE_AUTHORITY_SHA256")
        .env_remove("CREWMOOR_RATTLE_AUTHORITY_MODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    qchild
        .stdin
        .take()
        .unwrap()
        .write_all(query_event.to_string().as_bytes())
        .unwrap();
    let qout = qchild.wait_with_output().unwrap();
    let qval: Value = serde_json::from_slice(&qout.stdout).unwrap();
    assert_eq!(qval["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        qval["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("checker failure")
    );
}
