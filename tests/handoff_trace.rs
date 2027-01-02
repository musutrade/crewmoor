//! Comprehensive regression tests for Issue #144:
//! - Backward-compatible typed `Message.handoff` claims and system notice isolation
//! - Deterministic zero-guessing objective handoff verifier (`crewmoor message verify-handoff`)
//!   covering forged `head_sha`, broken ancestry, tampered evidence/log SHA-256, symlink/FIFO
//!   rejection without blocking, `--base HEAD` and shrunk CRAP scope detection, and opt-in
//!   `--verify-handoff` / `--fail-on-mismatch`
//! - Zero-write, lock-free, FIFO-safe unified causal timeline (`crewmoor trace TEAM_DIR`) across
//!   multi-turn `reply_to`, `unconfirmed`, `reconcile` (`ticket_revoked`), `team rotate` archives,
//!   feedback hooks, corrupt/unterminated JSONL lines, and `--sanitize` redaction.

use crewmoor::{
    authority::sha256::Sha256,
    config::{AgentKind, Host, Runtime},
    feedback::{self, Event},
    message::{
        Envelope, EvidenceFileClaim, FeedbackView, GateCheckClaim, HandoffClaim, HandoffKind,
        HandoffVerdict, Message, Receipt, VerificationStatus, format_receipt,
        format_verification_compact, verify_handoff, verify_message_handoff,
    },
    record::{Phase, Record},
    team::{Role, Team},
    trace::{format_trace_compact, trace_team},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize_hex()
}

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

struct SampleRepo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    c1: String,
    c2: String,
    c3: String,
    evidence_rel: String,
    evidence_sha: String,
    log_path: PathBuf,
    log_sha: String,
}

fn make_sample_repo() -> SampleRepo {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    run_git(&root, &["init", "-b", "main"]);
    fs::write(root.join("a.txt"), b"v1\n").unwrap();
    run_git(&root, &["add", "a.txt"]);
    run_git(&root, &["commit", "-m", "c1"]);
    let c1 = run_git(&root, &["rev-parse", "HEAD"]);

    fs::write(root.join("a.txt"), b"v2\n").unwrap();
    run_git(&root, &["add", "a.txt"]);
    run_git(&root, &["commit", "-m", "c2"]);
    let c2 = run_git(&root, &["rev-parse", "HEAD"]);

    fs::create_dir_all(root.join("evidence")).unwrap();
    let ev_bytes = b"verified evidence artifact\n";
    let ev_path = root.join("evidence/report.txt");
    fs::write(&ev_path, ev_bytes).unwrap();
    let log_bytes = b"all quality gates green\n";
    let log_path = root.join("evidence/crap.log");
    fs::write(&log_path, log_bytes).unwrap();

    fs::write(root.join("a.txt"), b"v3\n").unwrap();
    run_git(&root, &["add", "a.txt"]);
    run_git(&root, &["commit", "-m", "c3"]);
    let c3 = run_git(&root, &["rev-parse", "HEAD"]);
    run_git(&root, &["branch", "base-branch", &c1]);
    run_git(&root, &["branch", "mid-branch", &c2]);

    SampleRepo {
        _dir: dir,
        root,
        c1,
        c2,
        c3,
        evidence_rel: "evidence/report.txt".into(),
        evidence_sha: sha256_bytes(ev_bytes),
        log_path,
        log_sha: sha256_bytes(log_bytes),
    }
}

fn valid_claim(repo: &SampleRepo) -> HandoffClaim {
    HandoffClaim {
        kind: HandoffKind::DevHandoff,
        repo: repo.root.display().to_string(),
        base_sha: repo.c1.clone(),
        head_sha: repo.c3.clone(),
        evidence_files: vec![EvidenceFileClaim {
            path: repo.evidence_rel.clone(),
            sha256: repo.evidence_sha.clone(),
        }],
        gate_checks: vec![GateCheckClaim {
            name: "crap-incremental".into(),
            command: format!("scripts/crap-check --base {}", repo.c1),
            scope: format!("{}..{}", repo.c1, repo.c3),
            exit_code: 0,
            log_path: Some(repo.log_path.display().to_string()),
            log_sha256: Some(repo.log_sha.clone()),
        }],
        verdict: HandoffVerdict::Pass,
        workspace_mode: crewmoor::config::WorkspaceMode::ReadWrite,
    }
}

fn sample_message(claim: Option<HandoffClaim>) -> Message {
    Message {
        id: "handoff-001".into(),
        from: "dev".into(),
        to: "dispatcher".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: Some("req-001".into()),
        content: "Dev handoff complete.".into(),
        handoff: claim,
        reply_by: None,
        sla_hint: None,
    }
}

#[test]
fn typed_handoff_schema_is_backward_compatible_and_isolated_from_system_notices() {
    // Plain-text JSON without `handoff` still deserializes and omits `handoff` on re-serialization.
    let raw = r#"{"id":"m1","from":"lead","to":"worker","reply_to":null,"content":"hi"}"#;
    let plain: Message = serde_json::from_str(raw).unwrap();
    assert!(plain.handoff.is_none());
    plain.validate().unwrap();
    assert!(!serde_json::to_string(&plain).unwrap().contains("handoff"));

    let repo = make_sample_repo();
    let typed = sample_message(Some(valid_claim(&repo)));
    typed.validate().unwrap();

    // Business render includes clearly delineated unverified claim block.
    let biz_env = Envelope {
        team: "alpha",
        recipient_constraints: String::new(),
        feedback_view: None,
        message: &typed,
    };
    let rendered = biz_env.render().unwrap();
    assert!(rendered.contains("结构化交接声明（未核验声明，须客观验真）"));
    assert!(rendered.contains("dev_handoff"));

    // System notice ignores business handoff claims completely.
    let sys_env = Envelope {
        team: "alpha",
        recipient_constraints: String::new(),
        feedback_view: Some(FeedbackView {
            version: 1,
            fact: json!({"agent":"codex","feedback_instance":"i1","record":{"event":"SessionEnd","source":"native-hook"}}),
        }),
        message: &typed,
    };
    let sys_rendered = sys_env.render().unwrap();
    assert!(!sys_rendered.contains("结构化交接声明"));

    // Receipt compact formatting surfaces verification status when present.
    let verification = verify_handoff(typed.handoff.as_ref().unwrap());
    let receipt = Receipt {
        envelope: biz_env,
        transport: "accepted",
        native_turn: None,
        native_prompt: None,
        handoff_verification: Some(verification),
        orca_request_id: None,
        orca_old_host: false,
    };
    assert!(format_receipt(&receipt).contains("交接验真=verified"));

    // Validation catches bad SHAs, bad digests, control chars, and log_sha256 without log_path.
    validate_invalid_handoff_claims(&repo);
}

fn validate_invalid_handoff_claims(repo: &SampleRepo) {
    let mut bad_sha = valid_claim(repo);
    bad_sha.head_sha = "--exec=evil".into();
    assert!(bad_sha.validate().is_err());

    let mut bad_digest = valid_claim(repo);
    bad_digest.evidence_files[0].sha256 = "not-hex".into();
    assert!(bad_digest.validate().is_err());

    let mut bad_ctrl = valid_claim(repo);
    bad_ctrl.repo = "/tmp/bad\npath".into();
    assert!(bad_ctrl.validate().is_err());

    let mut orphan_log_sha = valid_claim(repo);
    orphan_log_sha.gate_checks[0].log_path = None;
    assert!(orphan_log_sha.validate().is_err());

    let mut too_many = valid_claim(repo);
    too_many.evidence_files = vec![
        EvidenceFileClaim {
            path: "a".into(),
            sha256: "a".repeat(64),
        };
        65
    ];
    assert!(too_many.validate().is_err());

    let mut too_many_gates = valid_claim(repo);
    too_many_gates.gate_checks = vec![
        GateCheckClaim {
            name: "g".into(),
            command: "true".into(),
            scope: "full".into(),
            exit_code: 0,
            log_path: None,
            log_sha256: None,
        };
        65
    ];
    assert!(too_many_gates.validate().is_err());

    assert_eq!(HandoffKind::AuditVerdict.to_string(), "audit_verdict");
    assert_eq!(HandoffKind::ReleaseReceipt.to_string(), "release_receipt");
    assert_eq!(HandoffVerdict::Fail.to_string(), "fail");
    assert_eq!(HandoffVerdict::Blocked.to_string(), "blocked");
    assert!(verify_message_handoff(&sample_message(None)).is_err());
}

#[test]
fn objective_verifier_accepts_valid_claim_and_reports_unverified_when_logs_omitted() {
    let repo = make_sample_repo();
    let ok_report = verify_handoff(&valid_claim(&repo));
    assert_eq!(ok_report.overall, VerificationStatus::Verified);
    assert_eq!(ok_report.business_completion, "unknown");
    let compact = format_verification_compact(&ok_report);
    assert!(compact.contains("交接验真：verified"));
    assert!(compact.contains("业务完成：unknown"));

    // Full workspace quality verify gate also verifies cleanly.
    let mut full_ws = valid_claim(&repo);
    full_ws.gate_checks[0].command =
        "cargo run --manifest-path tools/quality/Cargo.toml -- verify".into();
    full_ws.gate_checks[0].scope = "workspace".into();
    assert_eq!(
        verify_handoff(&full_ws).overall,
        VerificationStatus::Verified
    );

    // Explicit valid range `c1..c3` and ref-with-slash range `refs/heads/base-branch..HEAD` verify cleanly.
    let mut explicit_range = valid_claim(&repo);
    explicit_range.gate_checks[0].command = format!("crap-diff {}..{}", repo.c1, repo.c3);
    assert_eq!(
        verify_handoff(&explicit_range).overall,
        VerificationStatus::Verified
    );

    let mut slash_ref = valid_claim(&repo);
    slash_ref.gate_checks[0].command = "crap-diff refs/heads/base-branch..HEAD".into();
    slash_ref.gate_checks[0].scope = "refs/heads/base-branch..HEAD".into();
    assert_eq!(
        verify_handoff(&slash_ref).overall,
        VerificationStatus::Verified
    );

    // Omitted log_path or omitted log_sha256 honestly reports Unverified (never Verified).
    let mut no_log = valid_claim(&repo);
    no_log.gate_checks[0].log_path = None;
    no_log.gate_checks[0].log_sha256 = None;
    assert_eq!(
        verify_handoff(&no_log).overall,
        VerificationStatus::Unverified
    );

    let mut no_log_sha = valid_claim(&repo);
    no_log_sha.gate_checks[0].log_sha256 = None;
    assert_eq!(
        verify_handoff(&no_log_sha).overall,
        VerificationStatus::Unverified
    );

    // Claim with no evidence_files and no gate_checks is Unverified.
    let mut empty_claim = valid_claim(&repo);
    empty_claim.evidence_files.clear();
    empty_claim.gate_checks.clear();
    assert_eq!(
        verify_handoff(&empty_claim).overall,
        VerificationStatus::Unverified
    );

    // Unrecognizable CRAP range without full scope is Unverified.
    let mut unknown_scope = valid_claim(&repo);
    unknown_scope.gate_checks[0].command = "custom-crap-tool".into();
    unknown_scope.gate_checks[0].scope = "partial".into();
    assert_eq!(
        verify_handoff(&unknown_scope).overall,
        VerificationStatus::Unverified
    );
}

#[test]
fn objective_verifier_catches_forged_sha_tampered_digest_symlink_fifo_and_crap_cheats() {
    let repo = make_sample_repo();

    // 1. Forged non-existent head_sha -> Mismatch.
    let mut forged = valid_claim(&repo);
    forged.head_sha = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".into();
    let r_forged = verify_handoff(&forged);
    assert_eq!(r_forged.overall, VerificationStatus::Mismatch);
    assert!(has_mismatch(&r_forged.checks, "git_head_sha"));

    // 2. Reversed ancestry (base is descendant of head) -> Mismatch.
    let mut bad_anc = valid_claim(&repo);
    bad_anc.base_sha = repo.c3.clone();
    bad_anc.head_sha = repo.c1.clone();
    let r_anc = verify_handoff(&bad_anc);
    assert_eq!(r_anc.overall, VerificationStatus::Mismatch);
    assert!(has_mismatch(&r_anc.checks, "git_ancestry"));

    // 3. Missing / non-git repo -> Mismatch.
    let mut bad_repo = valid_claim(&repo);
    bad_repo.repo = "/nonexistent-crewmoor-repo-144".into();
    assert_eq!(
        verify_handoff(&bad_repo).overall,
        VerificationStatus::Mismatch
    );
    let non_git = tempfile::tempdir().unwrap();
    let mut not_git = valid_claim(&repo);
    not_git.repo = non_git.path().display().to_string();
    assert_eq!(
        verify_handoff(&not_git).overall,
        VerificationStatus::Mismatch
    );

    verify_tampered_files_and_special_inodes(&repo);
    verify_crap_cheat_patterns(&repo);
}

fn verify_tampered_files_and_special_inodes(repo: &SampleRepo) {
    // 4. Tampered evidence file SHA-256 and tampered log SHA-256 -> Mismatch.
    let mut tampered_ev = valid_claim(repo);
    tampered_ev.evidence_files[0].sha256 = "0".repeat(64);
    let r_ev = verify_handoff(&tampered_ev);
    assert_eq!(r_ev.overall, VerificationStatus::Mismatch);
    assert!(has_mismatch(&r_ev.checks, "evidence_file:"));

    let mut tampered_log = valid_claim(repo);
    tampered_log.gate_checks[0].log_sha256 = Some("f".repeat(64));
    let r_log = verify_handoff(&tampered_log);
    assert_eq!(r_log.overall, VerificationStatus::Mismatch);
    assert!(has_mismatch(&r_log.checks, "gate_log:"));

    // 5. Symlink evidence file -> rejected (Mismatch).
    let link_path = repo.root.join("evidence/link.txt");
    symlink(repo.root.join(&repo.evidence_rel), &link_path).unwrap();
    let mut sym_claim = valid_claim(repo);
    sym_claim.evidence_files[0].path = "evidence/link.txt".into();
    let r_sym = verify_handoff(&sym_claim);
    assert_eq!(r_sym.overall, VerificationStatus::Mismatch);
    assert!(has_detail(&r_sym.checks, "symlink rejected"));

    // 6. FIFO evidence file -> rejected immediately without blocking!
    let fifo_path = repo.root.join("evidence/trap.fifo");
    let status = Command::new("mkfifo").arg(&fifo_path).status().unwrap();
    assert!(status.success());
    let mut fifo_claim = valid_claim(repo);
    fifo_claim.evidence_files[0].path = "evidence/trap.fifo".into();
    let r_fifo = verify_handoff(&fifo_claim);
    assert_eq!(r_fifo.overall, VerificationStatus::Mismatch);
    assert!(has_detail(&r_fifo.checks, "FIFO"));

    // 7. Relative `..` traversal -> Mismatch.
    let mut trav_claim = valid_claim(repo);
    trav_claim.evidence_files[0].path = "../escape.txt".into();
    assert_eq!(
        verify_handoff(&trav_claim).overall,
        VerificationStatus::Mismatch
    );
}

fn verify_crap_cheat_patterns(repo: &SampleRepo) {
    // 8. `--base HEAD` CRAP cheat -> Mismatch.
    let mut base_head = valid_claim(repo);
    base_head.gate_checks[0].command = "scripts/crap-check --base HEAD".into();
    let r_bh = verify_handoff(&base_head);
    assert_eq!(r_bh.overall, VerificationStatus::Mismatch);
    assert!(has_detail(&r_bh.checks, "--base HEAD"));

    // 9. `--base=HEAD` cheat -> Mismatch.
    let mut base_eq_head = valid_claim(repo);
    base_eq_head.gate_checks[0].command = "scripts/crap-check --base=HEAD".into();
    assert_eq!(
        verify_handoff(&base_eq_head).overall,
        VerificationStatus::Mismatch
    );

    // 10. `--base <head_sha>` zero-diff cheat -> Mismatch.
    let mut base_is_head = valid_claim(repo);
    base_is_head.gate_checks[0].command = format!("scripts/crap-check --base {}", repo.c3);
    assert_eq!(
        verify_handoff(&base_is_head).overall,
        VerificationStatus::Mismatch
    );

    // 11. Shrunk base scope (`--base c2` when claim covers `c1..c3`) -> Mismatch.
    let mut shrunk = valid_claim(repo);
    shrunk.gate_checks[0].command = format!("scripts/crap-check --base {}", repo.c2);
    let r_shrunk = verify_handoff(&shrunk);
    assert_eq!(r_shrunk.overall, VerificationStatus::Mismatch);
    assert!(has_detail(&r_shrunk.checks, "shrinks scope"));

    // 12. Explicit `HEAD..HEAD` and shrunk `c2..c3` range -> Mismatch.
    let mut head_range = valid_claim(repo);
    head_range.gate_checks[0].command = "crap-diff HEAD..HEAD".into();
    assert_eq!(
        verify_handoff(&head_range).overall,
        VerificationStatus::Mismatch
    );

    let mut shrunk_range = valid_claim(repo);
    shrunk_range.gate_checks[0].command = format!("crap-diff {}..{}", repo.c2, repo.c3);
    assert_eq!(
        verify_handoff(&shrunk_range).overall,
        VerificationStatus::Mismatch
    );

    // 13. Duplicate `--base` flag bypass (`--base <base_sha> --base HEAD` / `--base=HEAD`) -> Mismatch.
    let mut dup_base = valid_claim(repo);
    dup_base.gate_checks[0].command = format!("scripts/crap-check --base {} --base HEAD", repo.c1);
    assert_eq!(
        verify_handoff(&dup_base).overall,
        VerificationStatus::Mismatch
    );

    let mut dup_base_eq = valid_claim(repo);
    dup_base_eq.gate_checks[0].command =
        format!("scripts/crap-check --base {} --base=HEAD", repo.c1);
    assert_eq!(
        verify_handoff(&dup_base_eq).overall,
        VerificationStatus::Mismatch
    );

    // 14. Contradictory shrunk `gate.scope` (`HEAD..HEAD`) alongside valid `--base` -> Mismatch.
    let mut bad_scope = valid_claim(repo);
    bad_scope.gate_checks[0].scope = "HEAD..HEAD".into();
    assert_eq!(
        verify_handoff(&bad_scope).overall,
        VerificationStatus::Mismatch
    );

    // 15. Shrunk ref-with-slash range (`refs/heads/mid-branch..HEAD` at c2) -> Mismatch.
    let mut shrunk_slash = valid_claim(repo);
    shrunk_slash.gate_checks[0].command = "crap-diff refs/heads/mid-branch..HEAD".into();
    shrunk_slash.gate_checks[0].scope = "refs/heads/mid-branch..HEAD".into();
    assert_eq!(
        verify_handoff(&shrunk_slash).overall,
        VerificationStatus::Mismatch
    );

    // 16. Non-zero gate exit code with verdict=pass -> Mismatch.
    let mut bad_exit = valid_claim(repo);
    bad_exit.gate_checks[0].exit_code = 1;
    let r_exit = verify_handoff(&bad_exit);
    assert_eq!(r_exit.overall, VerificationStatus::Mismatch);
    assert!(has_mismatch(&r_exit.checks, "gate_exit:"));
}

fn has_mismatch(checks: &[crewmoor::message::FactCheck], prefix: &str) -> bool {
    checks
        .iter()
        .any(|c| c.check.starts_with(prefix) && c.status == VerificationStatus::Mismatch)
}

fn has_detail(checks: &[crewmoor::message::FactCheck], needle: &str) -> bool {
    checks.iter().any(|c| c.detail.contains(needle))
}

#[test]
fn cli_verify_handoff_and_opt_in_send_verify_work_from_file_and_stdin() {
    let repo = make_sample_repo();
    let msg_ok = sample_message(Some(valid_claim(&repo)));
    let msg_path = repo.root.join("evidence/handoff.json");
    fs::write(&msg_path, serde_json::to_vec(&msg_ok).unwrap()).unwrap();

    // JSON output from file path.
    let out_json = run_cli(
        &["message", "verify-handoff", msg_path.to_str().unwrap()],
        None,
    );
    assert!(out_json.status.success());
    let parsed: Value = serde_json::from_slice(&out_json.stdout).unwrap();
    assert_eq!(parsed["overall"], "verified");
    assert_eq!(parsed["business_completion"], "unknown");

    // Compact output from stdin with tampered claim + `--fail-on-mismatch`.
    let mut bad = valid_claim(&repo);
    bad.gate_checks[0].command = "crap-check --base HEAD".into();
    let msg_bad = sample_message(Some(bad));
    let out_bad = run_cli(
        &[
            "message",
            "verify-handoff",
            "--compact",
            "--fail-on-mismatch",
            "-",
        ],
        Some(&serde_json::to_vec(&msg_bad).unwrap()),
    );
    assert!(!out_bad.status.success());
    let stdout_bad = String::from_utf8_lossy(&out_bad.stdout);
    assert!(stdout_bad.contains("交接验真：mismatch"), "{stdout_bad}");

    // Without `--fail-on-mismatch`, mismatch exits 0 with factual report (no auto-rejection).
    let out_fact = run_cli(
        &["message", "verify-handoff", "--json", "-"],
        Some(&serde_json::to_vec(&msg_bad).unwrap()),
    );
    assert!(out_fact.status.success());
    let parsed_bad: Value = serde_json::from_slice(&out_fact.stdout).unwrap();
    assert_eq!(parsed_bad["overall"], "mismatch");

    // `message send --verify-handoff` refuses BEFORE submit on mismatched handoff.
    let fake_binding = repo.root.join("evidence/binding.json");
    fs::write(&fake_binding, minimal_binding_json(&repo.root)).unwrap();
    let out_send = run_cli(
        &[
            "message",
            "send",
            "--verify-handoff",
            fake_binding.to_str().unwrap(),
            "-",
        ],
        Some(&serde_json::to_vec(&msg_bad).unwrap()),
    );
    assert!(!out_send.status.success());
    let stderr_send = String::from_utf8_lossy(&out_send.stderr);
    assert!(
        stderr_send.contains("handoff verification did not pass"),
        "{stderr_send}"
    );
}

#[test]
fn crewmoor_trace_reconstructs_multiturn_rotate_unconfirmed_reconcile_zero_write_and_fifo_safe() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let team_dir = base.join("teams/alpha");
    let reg = base.join("reg");
    let setup = populate_trace_fixture(&base, &team_dir, &reg);

    // Snapshot every path + mtime + size BEFORE running `crewmoor trace` to prove zero writes.
    let before = snapshot_tree(&base);

    let report = trace_team(&team_dir, false).unwrap();
    assert_eq!(report.business_completion, "unknown");
    assert_eq!(report.agent_state, "unknown");
    assert_eq!(report.roles.len(), 2);
    assert_eq!(report.roles[1].rotated_generations, vec![1]);
    assert!(report.roles[1].session_rejected_flag);

    // Verify monotonic sequencing and presence of every event kind across generations.
    let has_seq_order = report.events.windows(2).all(|w| w[0].seq + 1 == w[1].seq);
    assert!(has_seq_order);
    let has_gen1_receipt = report
        .events
        .iter()
        .any(|e| e.kind == "message_receipt" && e.generation == Some(1));
    assert!(has_gen1_receipt);
    let has_gen1_rot = report
        .events
        .iter()
        .any(|e| e.kind == "rotation" && e.generation == Some(1));
    assert!(has_gen1_rot);
    let has_revoked = report
        .events
        .iter()
        .any(|e| e.kind == "ticket_revoked" && e.causal_parent.as_deref() == Some("m-unconf"));
    assert!(has_revoked);
    let has_gen1_hook = report
        .events
        .iter()
        .any(|e| e.kind == "native_hook" && e.generation == Some(1));
    assert!(has_gen1_hook);
    let has_rejected = report.events.iter().any(|e| e.kind == "session_rejected");
    assert!(has_rejected);
    let has_report = report.events.iter().any(|e| e.kind == "business_report");
    assert!(has_report);

    // Verify causal chain stitching (`m-req -> m-reply`, and `m-unconf` had_unconfirmed + had_revoked).
    let req_chain = report
        .chains
        .iter()
        .find(|c| c.root_message_id == "m-req")
        .unwrap();
    assert_eq!(req_chain.message_ids, vec!["m-req", "m-reply"]);
    assert!(req_chain.had_accepted);
    assert_eq!(req_chain.business_completion, "unknown");

    let unconf_chain = report
        .chains
        .iter()
        .find(|c| c.root_message_id == "m-unconf")
        .unwrap();
    assert!(unconf_chain.had_unconfirmed);
    assert!(unconf_chain.had_revoked);

    // FIFO & corrupt/unterminated line were skipped safely with warnings, never blocking.
    assert!(report.incomplete);
    let has_fifo_warn = report.warnings.iter().any(|w| w.contains("symlink/FIFO"));
    assert!(has_fifo_warn);
    let has_corrupt_warn = report.warnings.iter().any(|w| w.contains("corrupt"));
    assert!(has_corrupt_warn);
    let has_unterm_warn = report.warnings.iter().any(|w| w.contains("unterminated"));
    assert!(has_unterm_warn);

    // CLI `--compact` and `--sanitize` modes.
    let compact = format_trace_compact(&report);
    assert!(compact.contains("业务完成=unknown"));
    assert!(compact.contains("Agent状态=unknown"));
    assert!(compact.contains("gen#1"));

    let out_san = run_cli(
        &["trace", team_dir.to_str().unwrap(), "--json", "--sanitize"],
        None,
    );
    assert!(out_san.status.success());
    let san_text = String::from_utf8_lossy(&out_san.stdout);
    assert!(san_text.contains("<redacted-team-dir>"));
    assert!(san_text.contains("<redacted-summary>"));
    assert!(!san_text.contains(&setup.secret_summary));

    let out_cmp = run_cli(&["trace", team_dir.to_str().unwrap(), "--compact"], None);
    assert!(out_cmp.status.success());

    let out_help = run_cli(&["trace", "--help"], None);
    assert!(out_help.status.success());

    // Error branches on CLI argument parsing.
    assert!(
        !run_cli(
            &["trace", "--compact", "--json", team_dir.to_str().unwrap()],
            None
        )
        .status
        .success()
    );
    assert!(
        !run_cli(&["trace", "--bogus", team_dir.to_str().unwrap()], None)
            .status
            .success()
    );
    assert!(!run_cli(&["trace"], None).status.success());
    assert!(
        !run_cli(&["message", "verify-handoff", "--bogus", "-"], None)
            .status
            .success()
    );
    assert!(
        !run_cli(&["message", "verify-handoff"], None)
            .status
            .success()
    );

    // Tree snapshot AFTER all trace runs MUST match BEFORE byte-for-byte (zero writes, zero locks).
    let after = snapshot_tree(&base);
    assert_eq!(before, after, "crewmoor trace must perform zero writes");
}

struct TraceFixture {
    secret_summary: String,
}

fn populate_trace_fixture(base: &Path, team_dir: &Path, reg: &Path) -> TraceFixture {
    let bin = base.join("bin");
    fs::write(&bin, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();

    fs::create_dir_all(team_dir.join("roles/lead")).unwrap();
    fs::create_dir_all(team_dir.join("roles/worker/rotations/1")).unwrap();

    let team = Team {
        schema_version: None,
        team: "alpha".into(),
        task: "issue-144".into(),
        runtime: Runtime::Tui,
        runtime_binary: bin.clone(),
        runtime_version: "herdr 0.9.5".into(),
        host_spec: Some(crewmoor::host::spec::HostTeamConfig::HerdrTui {
            host: Some(Host {
                socket: base.join("host.sock"),
                server_version: "0.9.5".into(),
                workspace_id: None,
            }),
            workspace_label: None,
        }),
        feedback_registry: reg.to_path_buf(),
        evidence: feedback::Evidence::Synthetic,
        dispatcher: "lead".into(),
        escalation_sink: None,
        roles: vec![
            make_role("lead", base, &bin),
            make_role("worker", base, &bin),
        ],
    };
    fs::write(
        team_dir.join("team.json"),
        serde_json::to_vec(&team).unwrap(),
    )
    .unwrap();

    let lead_ctx = reg_ctx(reg, base, "lead", "s-lead");
    let worker_old = reg_ctx(reg, base, "worker", "s-work-1");
    let worker_new = reg_ctx(reg, base, "worker", "s-work-2");

    fs::write(
        team_dir.join("roles/lead/context.json"),
        serde_json::to_vec(&lead_ctx).unwrap(),
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/worker/rotations/1/context.json"),
        serde_json::to_vec(&worker_old).unwrap(),
    )
    .unwrap();
    fs::write(
        team_dir.join("roles/worker/context.json"),
        serde_json::to_vec(&worker_new).unwrap(),
    )
    .unwrap();

    // Archived launch record for gen#1.
    let arch_cfg = crewmoor::config::Config {
        schema_version: None,
        team: "alpha".into(),
        role: "worker".into(),
        runtime: Runtime::Tui,
        cwd: base.to_path_buf(),
        store: base.join("store"),
        endpoint_dir: None,
        runtime_binary: bin.clone(),
        runtime_version: "herdr 0.9.5".into(),
        agent: AgentKind::Codex,
        agent_executable: bin,
        agent_version: None,
        agent_args: Vec::new(),
        host_spec: Some(crewmoor::host::spec::HostConfig::HerdrTui {
            host: team.tui_host().cloned(),
            workspace_label: None,
            team_workspace: None,
        }),
        feedback_instance: Some(worker_old.instance.clone()),
        initial_prompt: None,
        opencode: None,
        feedback_registry: Some(reg.to_path_buf()),
        tool_guard: None,
        label: None,
        trust_cwd: false,
        defer_initial_prompt: false,
        auto_compact_override: None,
    };
    let mut arch_rec =
        Record::prepare(arch_cfg, &team_dir.join("roles/worker/rotations/1/launch")).unwrap();
    arch_rec.phase = Phase::Stopped;
    arch_rec.handle = Some("w1:p2".into());
    arch_rec.save().unwrap();

    // Gen#1 receipts: m-req -> m-reply (with handoff metadata) + corrupt line + unterminated tail.
    let r1 = json!({
        "recorded_ms": 1000,
        "team": "alpha",
        "dispatcher_instance": lead_ctx.instance,
        "worker_instance": worker_old.instance,
        "id": "m-req",
        "from": "lead",
        "to": "worker",
        "delivery": "channel_accepted",
        "transport": "accepted"
    });
    let r2 = json!({
        "recorded_ms": 1200,
        "team": "alpha",
        "dispatcher_instance": lead_ctx.instance,
        "worker_instance": worker_old.instance,
        "id": "m-reply",
        "from": "worker",
        "to": "lead",
        "reply_to": "m-req",
        "delivery": "channel_accepted",
        "transport": "accepted",
        "handoff_kind": "dev_handoff",
        "handoff_verdict": "pass",
        "handoff_verification": "verified"
    });
    fs::write(
        team_dir.join("roles/worker/rotations/1/binding.json.receipts.jsonl"),
        format!("{r1}\n{r2}\n{{corrupt-json\n{{\"partial\":1"),
    )
    .unwrap();

    // Gen#2 (current) receipts: unconfirmed send + reconcile ticket_revoked.
    let r3 = json!({
        "recorded_ms": 2000,
        "team": "alpha",
        "dispatcher_instance": lead_ctx.instance,
        "worker_instance": worker_new.instance,
        "id": "m-unconf",
        "from": "lead",
        "to": "worker",
        "delivery": "unconfirmed",
        "failure_kind": "timeout"
    });
    let r4 = json!({
        "recorded_ms": 2500,
        "team": "alpha",
        "dispatcher_instance": lead_ctx.instance,
        "worker_instance": worker_new.instance,
        "id": "m-unconf",
        "from": "lead",
        "to": "worker",
        "delivery": "ticket_revoked",
        "failure_kind": "orphan_ticket_revoked"
    });
    fs::write(
        team_dir.join("roles/worker/binding.json.receipts.jsonl"),
        format!("{r3}\n{r4}\n"),
    )
    .unwrap();

    // Plant a FIFO on lead's receipts path to prove zero-blocking FIFO safety!
    let lead_fifo = team_dir.join("roles/lead/binding.json.receipts.jsonl");
    let st = Command::new("mkfifo").arg(&lead_fifo).status().unwrap();
    assert!(st.success());

    // Feedback events across old + new worker instances + session-rejected.flag.
    let secret_summary = "PRIVATE_HOST_DETAIL_XYZ".to_owned();
    write_events(
        reg,
        &worker_old.instance,
        &[
            Event {
                received_ms: 1100,
                source: "native-hook".into(),
                event: "Stop".into(),
                native_session_id: "s-work-1".into(),
                native: json!({"fully_idle": true}),
                summary: None,
            },
            Event {
                received_ms: 1150,
                source: "agent".into(),
                event: "handoff_note".into(),
                native_session_id: "s-work-1".into(),
                native: json!({}),
                summary: Some(secret_summary.clone()),
            },
        ],
    );
    write_events(
        reg,
        &worker_new.instance,
        &[Event {
            received_ms: 2600,
            source: "session-rejected".into(),
            event: "PreInvocation".into(),
            native_session_id: "s-work-rogue".into(),
            native: json!({}),
            summary: None,
        }],
    );
    fs::write(
        reg.join("instances")
            .join(&worker_new.instance)
            .join("session-rejected.flag"),
        b"rejected",
    )
    .unwrap();

    TraceFixture { secret_summary }
}

fn make_role(role: &str, cwd: &Path, bin: &Path) -> Role {
    Role {
        role: role.into(),
        cwd: cwd.to_path_buf(),
        agent: AgentKind::Codex,
        agent_executable: bin.to_path_buf(),
        agent_version: None,
        agent_args: Vec::new(),
        initial_prompt: None,
        message_constraint: None,
        tool_policy: None,
        host_placement: None,
        opencode: None,
        label: None,
        trust_cwd: false,
        auto_compact_override: None,
        workspace_mode: crewmoor::config::WorkspaceMode::ReadWrite,
    }
}

fn reg_ctx(reg: &Path, cwd: &Path, role: &str, sess: &str) -> feedback::Context {
    feedback::register(
        reg,
        feedback::Registration {
            team: "alpha".into(),
            role: role.into(),
            task: "issue-144".into(),
            cwd: cwd.to_path_buf(),
            agent: AgentKind::Codex,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some(sess.into()),
        },
    )
    .unwrap()
}

fn write_events(reg: &Path, instance: &str, events: &[Event]) {
    let dir = reg.join("instances").join(instance);
    fs::create_dir_all(&dir).unwrap();
    let mut text = String::new();
    for ev in events {
        text.push_str(&serde_json::to_string(ev).unwrap());
        text.push('\n');
    }
    fs::write(dir.join("events.jsonl"), text).unwrap();
}

fn minimal_binding_json(base: &Path) -> Vec<u8> {
    let ctx = |role: &str, inst: &str| {
        json!({
            "instance": inst,
            "registration": {
                "team": "alpha",
                "role": role,
                "task": "t1",
                "cwd": base,
                "agent": "codex",
                "evidence": "synthetic",
                "native_session_id": "s1"
            }
        })
    };
    let doc = json!({
        "team": "alpha",
        "socket_device": 0,
        "socket_inode": 0,
        "config": {
            "runtime": "tui",
            "runtime_binary": base.join("herdr"),
            "socket": base.join("s.sock"),
            "feedback_registry": base.join("reg"),
            "dispatcher": {"instance": "disp-1", "handle": "p1"},
            "worker": {"instance": "work-1", "handle": "p2"}
        },
        "dispatcher": {"context": ctx("lead", "disp-1"), "handle": "p1", "native_session": "s1"},
        "worker": {"context": ctx("worker", "work-1"), "handle": "p2", "native_session": "s1"}
    });
    serde_json::to_vec(&doc).unwrap()
}

fn run_cli(args: &[&str], stdin_bytes: Option<&[u8]>) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_crewmoor"));
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    if let Some(bytes) = stdin_bytes {
        child.stdin.take().unwrap().write_all(bytes).unwrap();
    }
    child.wait_with_output().unwrap()
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, (u64, i64, i64)> {
    let mut map = BTreeMap::new();
    walk_tree(root, &mut map);
    map
}

fn walk_tree(dir: &Path, map: &mut BTreeMap<PathBuf, (u64, i64, i64)>) {
    let entries = fs::read_dir(dir).unwrap();
    for entry in entries {
        let entry = entry.unwrap();
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).unwrap();
        map.insert(path.clone(), (meta.size(), meta.mtime(), meta.mtime_nsec()));
        if meta.is_dir() && !meta.file_type().is_symlink() {
            walk_tree(&path, map);
        }
    }
}
