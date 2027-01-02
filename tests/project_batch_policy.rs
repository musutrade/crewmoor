//! Comprehensive regression tests for Issue #145:
//! - Official `.crewmoor/project.json` contract validation (`crewmoor project validate`)
//! - Atomic `crewmoor batch prepare | check | disband` with batch-isolated per-worktree git
//!   excludes (zero shared `.git/info/exclude` mutation across concurrent batches) and full
//!   automatic rollback on partial failure
//! - Scoped & auditable `team allow-rule` (`--reason`, `--for-message`, `--expires`,
//!   `--until-rotate`) with audit trail and automatic expiry / `team rotate` convergence
//! - Role `workspace_mode = "read_only"` enforcement in `batch check`/`disband`, `team status`,
//!   and `message verify-handoff`
//! - Cross-component trust handshake (`crewmoor trust-check`) detecting SHA-256, symlink, and
//!   protocol/version drift.

use crewmoor::{
    authority::sha256::Sha256,
    batch::{BatchPrepareSpec, BatchRoleSpec, check_batch, disband_batch, prepare_batch},
    config::{AgentKind, Host, Runtime, WorkspaceMode},
    feedback,
    message::{
        Binding, Config as BindingConfig, EvidenceFileClaim, HandoffClaim, HandoffKind,
        HandoffVerdict, Member, Message, Peer, VerificationStatus, verify_handoff,
        verify_handoff_for_role, verify_message_handoff_with_binding,
    },
    project_contract::{load_and_validate, render_placeholders},
    record::{Phase, Record},
    team::{
        self, AllowRuleScope, Role, Team, allow_rule_scoped_with_trusted_checker,
        prune_expired_allow_rules,
    },
    tool_policy::Policy,
    trust::{TrustCheckOptions, format_trust_compact, run_trust_check},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::Command,
};

fn run_git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "CrewMoor Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "CrewMoor Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn sha256_file(path: &Path) -> String {
    let mut h = Sha256::new();
    h.update(&fs::read(path).unwrap());
    h.finalize_hex()
}

fn make_exec(path: &Path, body: &str) -> PathBuf {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_path_buf()
}

fn run_cli(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_crewmoor"))
        .args(args)
        .output()
        .unwrap()
}

fn init_sample_repo(dir: &Path) -> (PathBuf, String) {
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("README.md"), b"hello\n").unwrap();
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "initial"]);
    let head = run_git(&repo, &["rev-parse", "HEAD"]);
    (repo, head)
}

#[test]
fn project_contract_validates_crewmoor_json_and_rejects_bad_schema_placeholders_and_symlinks() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let official =
        manifest_dir.join("examples/crewmoor-issue-team/references/projects/crewmoor.json");
    let contract = load_and_validate(&official).unwrap();
    assert_eq!(contract.schema_version, 1);
    assert_eq!(contract.repo_slug, "crewmoor");
    assert_eq!(contract.github_repo, "musutrade/crewmoor");

    let out = run_cli(&["project", "validate", official.to_str().unwrap(), "--json"]);
    assert!(out.status.success());
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["valid"], true);
    assert!(
        run_cli(&["project", "validate", "--json", official.to_str().unwrap()])
            .status
            .success()
    );
    assert!(run_cli(&["project", "--help"]).status.success());
    assert!(!run_cli(&["project", "unknown"]).status.success());
    assert!(!run_cli(&["project", "validate"]).status.success());

    // Deterministic placeholder rendering catches unresolved `{{...}}`.
    let mut vars = BTreeMap::new();
    vars.insert("REPO", "/tmp/r");
    assert_eq!(
        render_placeholders("{{REPO}}/a", &vars).unwrap(),
        "/tmp/r/a"
    );
    assert!(render_placeholders("{{REPO}}/{{MISSING}}", &vars).is_err());

    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link.json");
    symlink(&official, &link).unwrap();
    assert!(load_and_validate(&link).is_err());

    assert_project_contract_validation_errors(&contract);
}

fn assert_project_contract_validation_errors(
    contract: &crewmoor::project_contract::ProjectContract,
) {
    let mut bad_ver = contract.clone();
    bad_ver.schema_version = 2;
    assert!(bad_ver.validate().is_err());

    let mut bad_slug = contract.clone();
    bad_slug.repo_slug = "a..b".into();
    assert!(bad_slug.validate().is_err());

    let mut bad_gh = contract.clone();
    bad_gh.github_repo = "not-a-slug".into();
    assert!(bad_gh.validate().is_err());
    bad_gh.github_repo = "a/b/c".into();
    assert!(bad_gh.validate().is_err());

    let mut bad_env = contract.clone();
    bad_env
        .clean_env
        .as_mut()
        .unwrap()
        .unset
        .push("1BAD".into());
    assert!(bad_env.validate().is_err());
    bad_env.clean_env.as_mut().unwrap().unset.pop();
    bad_env
        .clean_env
        .as_mut()
        .unwrap()
        .unset
        .push(String::new());
    assert!(bad_env.validate().is_err());

    let mut bad_gate = contract.clone();
    bad_gate.full_gates[0].command = "cargo {{UNRESOLVED}}".into();
    assert!(bad_gate.validate().is_err());
    bad_gate.full_gates[0].name = " ".into();
    assert!(bad_gate.validate().is_err());

    let mut bad_ov = contract.clone();
    bad_ov
        .restricted_rules_overrides
        .as_mut()
        .unwrap()
        .extra_entries[0]
        .label = " ".into();
    assert!(bad_ov.validate().is_err());

    let mut bad_probe = contract.clone();
    bad_probe.preflight_probes.as_mut().unwrap().restricted[0].command = " ".into();
    assert!(bad_probe.validate().is_err());

    let mut rel_off = contract.clone();
    rel_off.local_release.as_mut().unwrap().enabled = false;
    assert!(rel_off.validate().is_ok());

    let mut bad_rel = contract.clone();
    bad_rel
        .local_release
        .as_mut()
        .unwrap()
        .install_targets
        .clear();
    assert!(bad_rel.validate().is_err());

    let mut bad_mode = contract.clone();
    bad_mode.local_release.as_mut().unwrap().file_mode = Some("9999".into());
    assert!(bad_mode.validate().is_err());
}

#[test]
fn batch_prepare_concurrent_isolation_rollback_and_guarded_disband() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (repo, head_sha) = init_sample_repo(&base);

    let exclude_shared = repo.join(".git/info/exclude");
    let exclude_before = fs::read(&exclude_shared).unwrap();

    // Fake `tool-rule-hook` speaking the real `validate` + `hook` PreToolUse JSON protocol.
    let hook = make_exec(
        &base.join("fake-hook.sh"),
        "#!/bin/sh\n\
         if [ \"$1\" = \"validate\" ]; then test -f \"$2\" && exit 0; exit 1; fi\n\
         if [ \"$1\" = \"hook\" ]; then\n\
           if [ -z \"$TOOL_RULE_HOOK_RULES\" ] || [ ! -f \"$TOOL_RULE_HOOK_RULES\" ]; then exit 2; fi\n\
           if [ -n \"$TOOL_RULE_HOOK_VERIFY\" ] || [ -n \"$TOOL_RULE_HOOK_CONTEXT\" ]; then exit 3; fi\n\
           body=$(cat)\n\
           echo \"$body\" | grep -q '\"hook_event_name\":\"PreToolUse\"' || exit 4\n\
           echo \"$body\" | grep -q '\"tool_name\":\"Bash\"' || exit 5\n\
           if echo \"$body\" | grep -q 'cargo test'; then\n\
             printf '%s\\n' '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\",\"permissionDecisionReason\":\"Tool rule hook: denied.\\nMatched rule: deny cargo test\"}}'\n\
             exit 0\n\
           fi\n\
           printf '{}\\n'\n\
           exit 0\n\
         fi\n\
         exit 1\n",
    );
    let contract_path = base.join("project.json");
    fs::write(
        &contract_path,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "repo_slug": "sample",
            "github_repo": "org/sample",
            "restricted_rules_overrides": {
                "remove_argv_prefixes": [["npm"]],
                "extra_entries": [{"argv": ["cargo", "run", "verify"], "label": "deny verify"}]
            },
            "preflight_probes": {
                "restricted": [{"command": "cargo test --help", "expect": "deny"}],
                "release": [{"command": "cargo fmt --check", "expect": "allow"}]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let tpl_path = base.join("rules.tpl.json");
    fs::write(
        &tpl_path,
        r#"{"worktree":"{{WORKTREE}}","role":"{{ROLE}}","entries":[{"argv":["npm","test"],"label":"old-subcmd"},{"argv":["npx","tool"],"label":"keep-npx"}]}"#,
    )
    .unwrap();

    // Prepare TWO concurrent batches on the SAME repo with disjoint batch-private excludes.
    let spec_a = BatchPrepareSpec {
        batch_id: "batch-a".into(),
        repo: repo.clone(),
        base_ref: "HEAD".into(),
        batch_dir: base.join("batch-a"),
        project_contract: Some(contract_path.clone()),
        tool_rule_hook: Some(hook.clone()),
        team_dir: None,
        roles: vec![
            BatchRoleSpec {
                role: "dev".into(),
                branch: Some("feat/batch-a-dev".into()),
                workspace_mode: WorkspaceMode::ReadWrite,
                rules_template: Some(tpl_path.clone()),
                apply_restricted_overrides: true,
                exclude_patterns: vec![".hook-a/".into()],
                probe_profile: Some("restricted".into()),
            },
            BatchRoleSpec {
                role: "audit".into(),
                branch: None,
                workspace_mode: WorkspaceMode::ReadOnly,
                rules_template: Some(tpl_path.clone()),
                apply_restricted_overrides: true,
                exclude_patterns: vec![".hook-a/".into()],
                probe_profile: Some("restricted".into()),
            },
        ],
    };
    let manifest_a = prepare_batch(&spec_a).unwrap();
    assert_eq!(manifest_a.base_sha, head_sha);

    // Verify true prefix matching in `remove_argv_prefixes`: `["npm","test"]` removed, `["npx","tool"]` kept.
    let rendered_dev: Value = serde_json::from_slice(
        &fs::read(manifest_a.roles[0].rules_path.as_ref().unwrap()).unwrap(),
    )
    .unwrap();
    let rendered_entries = rendered_dev["entries"].as_array().unwrap();
    assert_eq!(rendered_entries.len(), 2);
    assert_eq!(rendered_entries[0]["argv"], json!(["npx", "tool"]));
    assert_eq!(
        rendered_entries[1]["argv"],
        json!(["cargo", "run", "verify"])
    );

    // Checker failure JSON MUST NOT vacuously pass an `expect: "deny"` preflight probe!
    assert_checker_failure_probe_rolls_back(&repo, &base, &contract_path, &tpl_path);

    let spec_b = BatchPrepareSpec {
        batch_id: "batch-b".into(),
        repo: repo.clone(),
        base_ref: "HEAD".into(),
        batch_dir: base.join("batch-b"),
        project_contract: Some(contract_path.clone()),
        tool_rule_hook: Some(hook.clone()),
        team_dir: None,
        roles: vec![BatchRoleSpec {
            role: "dev".into(),
            branch: Some("feat/batch-b-dev".into()),
            workspace_mode: WorkspaceMode::ReadWrite,
            rules_template: Some(tpl_path),
            apply_restricted_overrides: false,
            exclude_patterns: vec![".hook-b/".into()],
            probe_profile: Some("release".into()),
        }],
    };
    // Prepare batch-b via the CLI (`crewmoor batch prepare SPEC_JSON --json`).
    let spec_b_path = base.join("spec-b.json");
    fs::write(&spec_b_path, serde_json::to_vec_pretty(&spec_b).unwrap()).unwrap();
    let prep_b_out = run_cli(&["batch", "prepare", spec_b_path.to_str().unwrap(), "--json"]);
    assert!(prep_b_out.status.success());
    let manifest_b: crewmoor::batch::BatchManifest =
        serde_json::from_slice(&prep_b_out.stdout).unwrap();

    // Shared `<repo>/.git/info/exclude` MUST remain untouched!
    assert_eq!(fs::read(&exclude_shared).unwrap(), exclude_before);

    // Writing batch-private excluded files never dirties either batch or the other batch.
    fs::create_dir_all(manifest_a.roles[0].worktree.join(".hook-a")).unwrap();
    fs::write(manifest_a.roles[0].worktree.join(".hook-a/cfg"), b"a").unwrap();
    fs::create_dir_all(manifest_b.roles[0].worktree.join(".hook-b")).unwrap();
    fs::write(manifest_b.roles[0].worktree.join(".hook-b/cfg"), b"b").unwrap();
    assert!(check_batch(&spec_a.batch_dir).unwrap().ok);
    assert!(check_batch(&spec_b.batch_dir).unwrap().ok);

    // Partial failure in batch-fail MUST roll back its newly created worktree, branch, and dir!
    let bad_tpl = base.join("bad.tpl.json");
    fs::write(&bad_tpl, r#"{"leaked":"{{UNRESOLVED}}"}"#).unwrap();
    let spec_fail = BatchPrepareSpec {
        batch_id: "batch-fail".into(),
        repo: repo.clone(),
        base_ref: "HEAD".into(),
        batch_dir: base.join("batch-fail"),
        project_contract: Some(contract_path),
        tool_rule_hook: Some(hook),
        team_dir: None,
        roles: vec![
            BatchRoleSpec {
                role: "dev".into(),
                branch: Some("feat/should-rollback".into()),
                workspace_mode: WorkspaceMode::ReadWrite,
                rules_template: None,
                apply_restricted_overrides: false,
                exclude_patterns: Vec::new(),
                probe_profile: None,
            },
            BatchRoleSpec {
                role: "audit".into(),
                branch: None,
                workspace_mode: WorkspaceMode::ReadOnly,
                rules_template: Some(bad_tpl),
                apply_restricted_overrides: false,
                exclude_patterns: Vec::new(),
                probe_profile: None,
            },
        ],
    };
    let err = prepare_batch(&spec_fail).unwrap_err();
    assert!(err.to_string().contains("rollback completed"), "{err}");
    assert!(!spec_fail.batch_dir.exists());
    let branches = run_git(&repo, &["branch", "--list", "feat/should-rollback"]);
    assert!(branches.is_empty(), "rolled-back branch must not linger");

    // Read-only violation blocks disband WITHOUT destroying dirty state.
    let audit_wt = &manifest_a.roles[1].worktree;
    let rogue = audit_wt.join("rogue.txt");
    fs::write(&rogue, b"unauthorized write").unwrap();
    let chk_dirty = check_batch(&spec_a.batch_dir).unwrap();
    assert!(!chk_dirty.ok);
    assert!(disband_batch(&spec_a.batch_dir).is_err());
    assert!(rogue.exists(), "disband must never run git clean/reset");

    // Verify read_only handoff check also flags dirty worktree, catches self-claim downgrade, and passes once clean.
    let ev = audit_wt.join("README.md");
    let claim = HandoffClaim {
        kind: HandoffKind::AuditVerdict,
        repo: audit_wt.display().to_string(),
        base_sha: head_sha.clone(),
        head_sha: head_sha.clone(),
        evidence_files: vec![EvidenceFileClaim {
            path: "README.md".into(),
            sha256: sha256_file(&ev),
        }],
        gate_checks: Vec::new(),
        verdict: HandoffVerdict::Pass,
        workspace_mode: WorkspaceMode::ReadOnly,
    };
    assert_eq!(verify_handoff(&claim).overall, VerificationStatus::Mismatch);

    fs::remove_file(&rogue).unwrap();
    assert_eq!(verify_handoff(&claim).overall, VerificationStatus::Verified);

    // Even if a configured `read_only` role omits `workspace_mode` (defaulting to `read_write`),
    // `verify_handoff_for_role` flags the claim mismatch AND runs the cleanliness check.
    let mut downgraded = claim;
    downgraded.workspace_mode = WorkspaceMode::ReadWrite;
    let enforced = verify_handoff_for_role(&downgraded, Some(WorkspaceMode::ReadOnly));
    assert_eq!(enforced.overall, VerificationStatus::Mismatch);
    let has_claim_mismatch = enforced
        .checks
        .iter()
        .any(|c| c.check == "workspace_mode_claim" && c.status == VerificationStatus::Mismatch);
    assert!(has_claim_mismatch);

    // Unmerged commits on a batch-created branch MUST block `disband` (never `git branch -D` unmerged work).
    let dev_wt = &manifest_a.roles[0].worktree;
    fs::write(dev_wt.join("feature.txt"), b"unmerged work\n").unwrap();
    run_git(dev_wt, &["add", "feature.txt"]);
    run_git(dev_wt, &["commit", "-m", "unmerged feature"]);
    let chk_unmerged = check_batch(&spec_a.batch_dir).unwrap();
    assert!(!chk_unmerged.ok);
    assert!(disband_batch(&spec_a.batch_dir).is_err());
    // Fast-forward main to include the branch commit so safe `git branch -d` succeeds cleanly.
    run_git(&repo, &["merge", "--ff-only", "feat/batch-a-dev"]);

    // Clean disband of batch-a leaves batch-b completely intact.
    let disband_a = disband_batch(&spec_a.batch_dir).unwrap();
    assert!(disband_a.disbanded);
    assert!(!spec_a.batch_dir.exists());
    assert!(check_batch(&spec_b.batch_dir).unwrap().ok);

    // CLI batch check/disband, error cases, and --help coverage.
    assert!(run_cli(&["batch", "--help"]).status.success());
    assert!(
        !run_cli(&["batch", "bogus", spec_b.batch_dir.to_str().unwrap()])
            .status
            .success()
    );
    assert!(!run_cli(&["batch", "check"]).status.success());
    let out_chk = run_cli(&[
        "batch",
        "check",
        "--json",
        spec_b.batch_dir.to_str().unwrap(),
    ]);
    assert!(out_chk.status.success());
    let out_dis = run_cli(&[
        "batch",
        "disband",
        spec_b.batch_dir.to_str().unwrap(),
        "--json",
    ]);
    assert!(out_dis.status.success());
    assert!(!spec_b.batch_dir.exists());

    assert_batch_validation_errors(&repo, &base);
}

fn assert_checker_failure_probe_rolls_back(
    repo: &Path,
    base: &Path,
    contract_path: &Path,
    tpl_path: &Path,
) {
    let broken_hook = make_exec(
        &base.join("broken-hook.sh"),
        "#!/bin/sh\n\
         if [ \"$1\" = \"validate\" ]; then exit 0; fi\n\
         printf '%s\\n' '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\",\"permissionDecisionReason\":\"Tool rule hook: denied.\\nMatched rule: checker failure\"}}'\n",
    );
    let spec = BatchPrepareSpec {
        batch_id: "batch-checker-fail".into(),
        repo: repo.to_path_buf(),
        base_ref: "HEAD".into(),
        batch_dir: base.join("batch-checker-fail"),
        project_contract: Some(contract_path.to_path_buf()),
        tool_rule_hook: Some(broken_hook),
        team_dir: None,
        roles: vec![BatchRoleSpec {
            role: "dev".into(),
            branch: Some("feat/should-rollback-checker".into()),
            workspace_mode: WorkspaceMode::ReadWrite,
            rules_template: Some(tpl_path.to_path_buf()),
            apply_restricted_overrides: false,
            exclude_patterns: Vec::new(),
            probe_profile: Some("restricted".into()),
        }],
    };
    let err = prepare_batch(&spec).unwrap_err().to_string();
    assert!(err.contains("checker error"), "{err}");
    assert!(!spec.batch_dir.exists());
}

fn assert_batch_validation_errors(repo: &Path, base: &Path) {
    let mut empty_roles = BatchPrepareSpec {
        batch_id: "b-err".into(),
        repo: repo.to_path_buf(),
        base_ref: "HEAD".into(),
        batch_dir: base.join("b-err"),
        project_contract: None,
        tool_rule_hook: None,
        team_dir: None,
        roles: Vec::new(),
    };
    assert!(prepare_batch(&empty_roles).is_err());

    empty_roles.roles = vec![BatchRoleSpec {
        role: "dev".into(),
        branch: Some("-bad".into()),
        workspace_mode: WorkspaceMode::ReadWrite,
        rules_template: None,
        apply_restricted_overrides: false,
        exclude_patterns: Vec::new(),
        probe_profile: None,
    }];
    assert!(prepare_batch(&empty_roles).is_err());

    empty_roles.roles[0].branch = Some("feat/dup".into());
    empty_roles.roles.push(empty_roles.roles[0].clone());
    assert!(prepare_batch(&empty_roles).is_err());

    empty_roles.roles[1].role = "audit".into();
    assert!(prepare_batch(&empty_roles).is_err());

    // Linked team_dir missing -> `check_batch` reports unreadable team status.
    let linked = BatchPrepareSpec {
        batch_id: "b-linked-err".into(),
        repo: repo.to_path_buf(),
        base_ref: "HEAD".into(),
        batch_dir: base.join("b-linked-err"),
        project_contract: None,
        tool_rule_hook: None,
        team_dir: Some(base.join("nonexistent-team")),
        roles: vec![BatchRoleSpec {
            role: "audit".into(),
            branch: None,
            workspace_mode: WorkspaceMode::ReadOnly,
            rules_template: None,
            apply_restricted_overrides: false,
            exclude_patterns: Vec::new(),
            probe_profile: None,
        }],
    };
    let m = prepare_batch(&linked).unwrap();
    assert!(!check_batch(&linked.batch_dir).unwrap().ok);
    // Remove worktree directory to also exercise missing worktree check path.
    fs::remove_dir_all(&m.roles[0].worktree).unwrap();
    assert!(!check_batch(&linked.batch_dir).unwrap().ok);
    let _ = run_git(repo, &["worktree", "prune"]);
    let _ = fs::remove_dir_all(&linked.batch_dir);
}

#[test]
fn scoped_allow_rule_audits_prunes_expired_converges_on_rotate_and_status_checks_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (repo, _) = init_sample_repo(&base);
    let sock = base.join("host.sock");
    let _listener = UnixListener::bind(&sock).unwrap();

    // Fake `tool-rule-hook` supporting `rules-update <rules> <staged>`.
    let checker = make_exec(
        &base.join("tool-rule-hook"),
        "#!/bin/sh\n\
         if [ \"$1\" = \"--version\" ]; then echo 'tool-rule-hook 0.1.0'; exit 0; fi\n\
         if [ \"$1\" = \"rules-update\" ]; then cp \"$3\" \"$2\"; exit 0; fi\n\
         exit 0\n",
    );
    let agent_bin = make_exec(&base.join("agent-bin"), "#!/bin/sh\nexit 0\n");
    let rules_path = base.join("worker.rules.json");
    fs::write(&rules_path, r#"{"entries":[]}"#).unwrap();

    let team_dir = base.join("teams/alpha");
    let reg = base.join("reg");
    fs::create_dir_all(team_dir.join("roles/lead")).unwrap();
    fs::create_dir_all(team_dir.join("roles/worker")).unwrap();

    let policy = Policy {
        checker: checker.clone(),
        rules: rules_path.clone(),
        opencode_plugin: None,
        session_store: None,
        session_scope: None,
    };
    let team = Team {
        schema_version: None,
        team: "alpha".into(),
        task: "issue-145".into(),
        runtime: Runtime::Tui,
        runtime_binary: agent_bin.clone(),
        runtime_version: "herdr 0.9.5".into(),
        host_spec: Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
            host: Some(Host {
                socket: sock.clone(),
                server_version: "0.9.5".into(),
                workspace_id: None,
            }),
            workspace_label: None,
        }),
        feedback_registry: reg.clone(),
        evidence: feedback::Evidence::Synthetic,
        dispatcher: "lead".into(),
        escalation_sink: None,
        roles: vec![
            role_spec("lead", &repo, &agent_bin, None, WorkspaceMode::ReadWrite),
            role_spec(
                "worker",
                &repo,
                &agent_bin,
                Some(policy),
                WorkspaceMode::ReadOnly,
            ),
        ],
    };
    fs::write(
        team_dir.join("team.json"),
        serde_json::to_vec(&team).unwrap(),
    )
    .unwrap();

    // Create launched records for lead and worker.
    prepare_observed_role(&team, &team_dir, "lead", &sock, None);
    prepare_observed_role(
        &team,
        &team_dir,
        "worker",
        &sock,
        Some((&checker, &rules_path)),
    );

    // 1. Check `team status` detects read_only cleanliness and flags dirty write.
    let st_clean = team::status(&team_dir).unwrap();
    assert_eq!(st_clean.roles[1].workspace_read_only_clean, Some(true));
    let dirty_file = repo.join("audit-oops.txt");
    fs::write(&dirty_file, b"dirty").unwrap();
    let st_dirty = team::status(&team_dir).unwrap();
    assert_eq!(st_dirty.roles[1].workspace_read_only_clean, Some(false));
    let has_ro_err = st_dirty.roles[1]
        .errors
        .iter()
        .any(|e| e.stage == "workspace_read_only");
    assert!(has_ro_err);
    fs::remove_file(&dirty_file).unwrap();

    // 1b. Linked batch check against this real `team_dir` fails closed while roles are `running`.
    let linked_spec = BatchPrepareSpec {
        batch_id: "linked-ok".into(),
        repo: repo.clone(),
        base_ref: "HEAD".into(),
        batch_dir: base.join("linked-ok"),
        project_contract: None,
        tool_rule_hook: None,
        team_dir: Some(team_dir.clone()),
        roles: vec![BatchRoleSpec {
            role: "audit".into(),
            branch: None,
            workspace_mode: WorkspaceMode::ReadOnly,
            rules_template: None,
            apply_restricted_overrides: false,
            exclude_patterns: Vec::new(),
            probe_profile: None,
        }],
    };
    prepare_batch(&linked_spec).unwrap();
    let linked_running = check_batch(&linked_spec.batch_dir).unwrap();
    assert!(!linked_running.ok);
    assert!(disband_batch(&linked_spec.batch_dir).is_err());

    // 2. Grant scoped allow-rules: reject invalid reason and past `--expires`; test expiry, permanent re-grant, carry-forward, and `--until-rotate`.
    let bad_scope = AllowRuleScope {
        reason: Some("   ".into()),
        for_message: None,
        expires_epoch_s: None,
        until_rotate: false,
    };
    assert!(
        allow_rule_scoped_with_trusted_checker(
            &team_dir,
            "worker",
            &["cargo".into()],
            false,
            &bad_scope,
            Some(&checker),
        )
        .is_err()
    );
    let past_scope = AllowRuleScope {
        reason: Some("already expired".into()),
        for_message: None,
        expires_epoch_s: Some(1_000),
        until_rotate: false,
    };
    assert!(
        allow_rule_scoped_with_trusted_checker(
            &team_dir,
            "worker",
            &["cargo".into()],
            false,
            &past_scope,
            Some(&checker),
        )
        .is_err()
    );
    let argv1 = ["cargo", "test", "--test", "one"].map(String::from);
    let argv2 = ["cargo", "test", "--test", "two"].map(String::from);
    let argv_carry = ["cargo", "test", "--test", "carry"].map(String::from);
    let argv_perm = ["cargo", "test", "--test", "perm"].map(String::from);
    let scope1 = AllowRuleScope {
        reason: Some("short expiry".into()),
        for_message: Some("msg-1".into()),
        expires_epoch_s: Some(4_000_000_000),
        until_rotate: false,
    };
    let scope2 = AllowRuleScope {
        reason: Some("rotate bound".into()),
        for_message: Some("msg-2".into()),
        expires_epoch_s: None,
        until_rotate: true,
    };
    let scope_carry = AllowRuleScope {
        reason: Some("carry across rotate".into()),
        for_message: None,
        expires_epoch_s: Some(4_100_000_000),
        until_rotate: false,
    };
    allow_rule_scoped_with_trusted_checker(
        &team_dir,
        "worker",
        &argv1,
        false,
        &scope1,
        Some(&checker),
    )
    .unwrap();
    allow_rule_scoped_with_trusted_checker(
        &team_dir,
        "worker",
        &argv2,
        true,
        &scope2,
        Some(&checker),
    )
    .unwrap();
    allow_rule_scoped_with_trusted_checker(
        &team_dir,
        "worker",
        &argv_carry,
        false,
        &scope_carry,
        Some(&checker),
    )
    .unwrap();
    // Grant `argv_perm` scoped first, then re-grant permanently -> stale scoped entry must be dropped.
    allow_rule_scoped_with_trusted_checker(
        &team_dir,
        "worker",
        &argv_perm,
        false,
        &scope2,
        Some(&checker),
    )
    .unwrap();
    allow_rule_scoped_with_trusted_checker(
        &team_dir,
        "worker",
        &argv_perm,
        false,
        &AllowRuleScope::default(),
        Some(&checker),
    )
    .unwrap();

    let audit_text =
        fs::read_to_string(team_dir.join("roles/worker/allow-rules.audit.jsonl")).unwrap();
    assert!(audit_text.contains("short expiry"));
    assert!(audit_text.contains("rotate bound"));

    // 3. Prune expired rules -> argv1 removed, argv2/argv_carry/argv_perm retained.
    let pruned =
        prune_expired_allow_rules(&team_dir, "worker", 4_000_000_001, Some(&checker)).unwrap();
    assert_eq!(pruned, 1);
    let rules_mid: Value = serde_json::from_slice(&fs::read(&rules_path).unwrap()).unwrap();
    assert_eq!(
        rules_mid["allow"],
        json!([
            ["cargo", "test", "--test", "two"],
            ["cargo", "test", "--test", "carry"],
            ["cargo", "test", "--test", "perm"]
        ])
    );

    // 4. Rotate worker -> argv2 (`until_rotate`) converges, argv_perm stays permanent, and
    //    unexpired `argv_carry` is carried forward to active `roles/worker/allow-rules.scoped.json`!
    let mut stop_fn = |root: &Path| {
        let mut rec = Record::load(root)?;
        rec.phase = Phase::Stopped;
        rec.save()?;
        Ok(rec)
    };
    let mut launch_fn = |cfg: crewmoor::config::Config, root: &Path| {
        let mut rec = Record::prepare(cfg, root)?;
        rec.phase = Phase::Observed;
        rec.accepted = Some(true);
        rec.handle = Some("w1:p9".into());
        rec.save()?;
        Ok(rec)
    };
    team::rotate(&team_dir, "worker", &mut stop_fn, &mut launch_fn).unwrap();

    let rules_after: Value = serde_json::from_slice(&fs::read(&rules_path).unwrap()).unwrap();
    assert_eq!(
        rules_after["allow"],
        json!([
            ["cargo", "test", "--test", "carry"],
            ["cargo", "test", "--test", "perm"]
        ])
    );
    assert_eq!(rules_after["skip_source"], json!([]));
    let arch_audit =
        fs::read_to_string(team_dir.join("roles/worker/rotations/1/allow-rules.audit.jsonl"))
            .unwrap();
    assert!(arch_audit.contains("rotate_converge"));

    // Prune after rotation expires the carried-forward `argv_carry`, leaving permanent `argv_perm`.
    let pruned_post_rotate =
        prune_expired_allow_rules(&team_dir, "worker", 4_100_000_001, Some(&checker)).unwrap();
    assert_eq!(pruned_post_rotate, 1);
    let rules_final: Value = serde_json::from_slice(&fs::read(&rules_path).unwrap()).unwrap();
    assert_eq!(
        rules_final["allow"],
        json!([["cargo", "test", "--test", "perm"]])
    );

    // 5. Verify `verify_message_handoff_with_binding` enforces `team.json` `read_only` even when
    //    the sender omits `workspace_mode` in `HandoffClaim` (defaulting to `read_write`).
    let head = run_git(&repo, &["rev-parse", "HEAD"]);
    let binding = sample_binding_for_team(&team, &team_dir, &sock);
    let mut msg = Message {
        id: "msg-handoff-1".into(),
        from: "worker".into(),
        to: "lead".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "audit complete".into(),
        handoff: Some(HandoffClaim {
            kind: HandoffKind::AuditVerdict,
            repo: repo.display().to_string(),
            base_sha: head.clone(),
            head_sha: head,
            evidence_files: vec![EvidenceFileClaim {
                path: "README.md".into(),
                sha256: sha256_file(&repo.join("README.md")),
            }],
            gate_checks: Vec::new(),
            verdict: HandoffVerdict::Pass,
            workspace_mode: WorkspaceMode::ReadWrite,
        }),
        reply_by: None,
        sla_hint: None,
    };
    let enforced_binding = verify_message_handoff_with_binding(&binding, &msg).unwrap();
    assert_eq!(enforced_binding.overall, VerificationStatus::Mismatch);
    msg.handoff.as_mut().unwrap().workspace_mode = WorkspaceMode::ReadOnly;
    let verified_binding = verify_message_handoff_with_binding(&binding, &msg).unwrap();
    assert_eq!(verified_binding.overall, VerificationStatus::Verified);

    // 6. Mark both roles Stopped -> linked batch check now passes and disbands cleanly!
    for role_name in ["lead", "worker"] {
        let mut rec = Record::load(&team_dir.join("roles").join(role_name).join("launch")).unwrap();
        rec.phase = Phase::Stopped;
        rec.save().unwrap();
    }
    assert!(check_batch(&linked_spec.batch_dir).unwrap().ok);
    disband_batch(&linked_spec.batch_dir).unwrap();
}

#[test]
fn trust_check_verifies_components_and_detects_sha256_symlink_and_protocol_drift() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let checker = make_exec(
        &base.join("tool-rule-hook"),
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'tool-rule-hook 0.1.0'; exit 0; fi\nexit 1\n",
    );
    let checker_sha = sha256_file(&checker);

    // 1. Trusted checker with matching SHA-256 -> trusted (verifies CMRA/v4 protocol metadata).
    let ok = run_trust_check(&TrustCheckOptions {
        checker: Some(checker.clone()),
        expected_checker_sha256: Some(checker_sha.clone()),
        authority: None,
        expected_authority_sha256: None,
    });
    assert!(!ok.drift_detected);
    assert_eq!(ok.overall, "trusted");
    assert_eq!(ok.cmra_protocol_version, 4);
    assert_eq!(ok.cmra_required_capabilities, 0x001F);
    let compact = format_trust_compact(&ok);
    assert!(compact.contains("信任锚握手：trusted"));

    // 1b. Real compiled ELF binary executes via `/proc/self/fd/<fd>` `--version` cleanly.
    let real_elf = PathBuf::from(env!("CARGO_BIN_EXE_crewmoor"));
    let elf_ok = run_trust_check(&TrustCheckOptions {
        checker: Some(real_elf),
        expected_checker_sha256: None,
        authority: None,
        expected_authority_sha256: None,
    });
    assert!(!elf_ok.drift_detected);
    assert_eq!(elf_ok.overall, "trusted");

    // 1c. Non-executable file (lacking 0o111) -> rejected as drift before exec.
    let non_exec = base.join("non-exec-hook");
    fs::write(&non_exec, "#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o600)).unwrap();
    let non_exec_rep = run_trust_check(&TrustCheckOptions {
        checker: Some(non_exec),
        expected_checker_sha256: None,
        authority: None,
        expected_authority_sha256: None,
    });
    assert!(non_exec_rep.drift_detected);

    // 2. SHA-256 drift -> drift_detected = true, CLI exits non-zero.
    let drifted = run_trust_check(&TrustCheckOptions {
        checker: Some(checker.clone()),
        expected_checker_sha256: Some("0".repeat(64)),
        authority: None,
        expected_authority_sha256: None,
    });
    assert!(drifted.drift_detected);
    assert_eq!(drifted.overall, "drift");

    let out_drift = run_cli(&[
        "trust-check",
        "--compact",
        "--checker",
        checker.to_str().unwrap(),
        "--expected-checker-sha256",
        &"0".repeat(64),
    ]);
    assert!(!out_drift.status.success());

    // 3. Symlinked checker -> rejected as drift.
    let link = base.join("hook-link");
    symlink(&checker, &link).unwrap();
    let sym = run_trust_check(&TrustCheckOptions {
        checker: Some(link),
        expected_checker_sha256: None,
        authority: None,
        expected_authority_sha256: None,
    });
    assert!(sym.drift_detected);

    // 4. Non-ELF fake authority binary & bad checker probes -> rejected as drift.
    let bad_auth = make_exec(&base.join("bad-auth"), "#!/bin/sh\nexit 0\n");
    let auth_drift = run_trust_check(&TrustCheckOptions {
        checker: None,
        expected_checker_sha256: None,
        authority: Some(bad_auth.clone()),
        expected_authority_sha256: None,
    });
    assert!(auth_drift.drift_detected);

    let fail_checker = make_exec(&base.join("fail-hook"), "#!/bin/sh\nexit 1\n");
    let empty_checker = make_exec(&base.join("empty-hook"), "#!/bin/sh\nexit 0\n");
    assert!(
        run_trust_check(&TrustCheckOptions {
            checker: Some(fail_checker.clone()),
            expected_checker_sha256: Some("not-hex".into()),
            authority: None,
            expected_authority_sha256: None,
        })
        .drift_detected
    );
    assert!(
        run_trust_check(&TrustCheckOptions {
            checker: Some(fail_checker),
            expected_checker_sha256: None,
            authority: None,
            expected_authority_sha256: None,
        })
        .drift_detected
    );
    assert!(
        run_trust_check(&TrustCheckOptions {
            checker: Some(empty_checker),
            expected_checker_sha256: None,
            authority: None,
            expected_authority_sha256: None,
        })
        .drift_detected
    );

    // CLI `--json`, `--authority`, `--expected-authority-sha256`, missing-val & `--help` coverage.
    assert!(run_cli(&["trust-check", "--help"]).status.success());
    let out_ok = run_cli(&[
        "trust-check",
        "--json",
        "--checker",
        checker.to_str().unwrap(),
        "--expected-checker-sha256",
        &checker_sha,
    ]);
    assert!(out_ok.status.success());
    assert!(
        !run_cli(&[
            "trust-check",
            "--authority",
            bad_auth.to_str().unwrap(),
            "--expected-authority-sha256",
            &"a".repeat(64),
        ])
        .status
        .success()
    );
    assert!(!run_cli(&["trust-check", "--checker"]).status.success());
    let out_bad_opt = run_cli(&["trust-check", "--bogus"]);
    assert!(!out_bad_opt.status.success());
}

fn role_spec(
    name: &str,
    cwd: &Path,
    bin: &Path,
    tool_policy: Option<Policy>,
    workspace_mode: WorkspaceMode,
) -> Role {
    Role {
        role: name.into(),
        cwd: cwd.to_path_buf(),
        agent: AgentKind::Codex,
        agent_executable: bin.to_path_buf(),
        agent_version: None,
        agent_args: Vec::new(),
        initial_prompt: None,
        message_constraint: None,
        tool_policy,
        host_placement: None,
        opencode: None,
        label: None,
        trust_cwd: false,
        auto_compact_override: None,
        workspace_mode,
    }
}

fn prepare_observed_role(
    team: &Team,
    team_dir: &Path,
    role: &str,
    sock: &Path,
    guard: Option<(&Path, &Path)>,
) {
    let ctx = feedback::register(
        &team.feedback_registry,
        feedback::Registration {
            team: team.team.clone(),
            role: role.into(),
            task: team.task.clone(),
            cwd: team.roles[0].cwd.clone(),
            agent: AgentKind::Codex,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some(format!("sess-{role}")),
        },
    )
    .unwrap();
    fs::write(
        team_dir.join("roles").join(role).join("context.json"),
        serde_json::to_vec(&ctx).unwrap(),
    )
    .unwrap();
    let cfg = crewmoor::config::Config {
        schema_version: None,
        team: team.team.clone(),
        role: role.into(),
        runtime: Runtime::Tui,
        cwd: team.roles[0].cwd.clone(),
        store: team_dir.join("store"),
        endpoint_dir: None,
        runtime_binary: team.runtime_binary.clone(),
        runtime_version: team.runtime_version.clone(),
        agent: AgentKind::Codex,
        agent_executable: team.runtime_binary.clone(),
        agent_version: None,
        agent_args: Vec::new(),
        host_spec: Some(crewmoor::host::spec::HostConfig::HerdrTui {
            host: Some(Host {
                socket: sock.to_path_buf(),
                server_version: "0.9.5".into(),
                workspace_id: None,
            }),
            workspace_label: None,
            team_workspace: None,
        }),
        feedback_instance: Some(ctx.instance),
        initial_prompt: None,
        opencode: None,
        feedback_registry: Some(team.feedback_registry.clone()),
        tool_guard: guard.map(|(checker, rules)| crewmoor::tool_policy::Guard {
            snapshot: team_dir.join("roles").join(role).join("tool-policy.json"),
            checker: checker.to_path_buf(),
            rules: Some(rules.to_path_buf()),
            verifier: Some(team.runtime_binary.clone()),
            codex_args: None,
            session_store: None,
            session_scope: None,
            settings: None,
            plugin: None,
        }),
        label: None,
        trust_cwd: false,
        defer_initial_prompt: false,
        auto_compact_override: None,
    };
    let mut rec = Record::prepare(cfg, &team_dir.join("roles").join(role).join("launch")).unwrap();
    rec.phase = Phase::Observed;
    rec.accepted = Some(true);
    rec.handle = Some(format!("w1:p-{role}"));
    rec.host_state = crewmoor::host::spec::HostRecordState::HerdrTui {
        socket_inode: None,
        terminal_id: None,
        workspace_id: Some("w1".into()),
        tab_id: None,
        workspace_owned: None,
    };
    rec.capture_socket().unwrap();
    rec.save().unwrap();
}

fn sample_binding_for_team(team: &Team, team_dir: &Path, sock: &Path) -> Binding {
    let lead_ctx: feedback::Context =
        serde_json::from_slice(&fs::read(team_dir.join("roles/lead/context.json")).unwrap())
            .unwrap();
    let worker_ctx: feedback::Context =
        serde_json::from_slice(&fs::read(team_dir.join("roles/worker/context.json")).unwrap())
            .unwrap();
    Binding {
        schema_version: Some(crewmoor::config::CURRENT_SCHEMA_VERSION),
        config: BindingConfig {
            runtime: Runtime::Tui,
            host_spec: Some(crewmoor::host::spec::HostMessageConfig::HerdrTui {}),
            runtime_binary: team.runtime_binary.clone(),
            socket: sock.to_path_buf(),
            feedback_registry: team.feedback_registry.clone(),
            team_config: Some(team_dir.join("team.json")),
            worker_constraint: None,
            dispatcher: Peer {
                instance: lead_ctx.instance.clone(),
                handle: "w1:p-lead".into(),
                agent_executable: Some(team.runtime_binary.clone()),
                launch: None,
            },
            worker: Peer {
                instance: worker_ctx.instance.clone(),
                handle: "w1:p-worker".into(),
                agent_executable: Some(team.runtime_binary.clone()),
                launch: None,
            },
        },
        team: team.team.clone(),
        host_binding: crewmoor::host::spec::HostBindingState::HerdrTui {
            socket_device: 0,
            socket_inode: 0,
        },
        dispatcher: Member {
            context: lead_ctx,
            handle: "w1:p-lead".into(),
            host_member: crewmoor::host::spec::HostMemberState::HerdrTui {
                terminal_id: None,
                workspace_id: Some("w1".into()),
                process: None,
            },
            native_session: Some("sess-lead".into()),
            opencode: None,
        },
        worker: Member {
            context: worker_ctx,
            handle: "w1:p-worker".into(),
            host_member: crewmoor::host::spec::HostMemberState::HerdrTui {
                terminal_id: None,
                workspace_id: Some("w1".into()),
                process: None,
            },
            native_session: Some("sess-worker".into()),
            opencode: None,
        },
        remote: None,
    }
}
