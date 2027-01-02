//! Runtime integration and fail-closed fault-injection tests for `CMRA` v1.
//!
//! Covers:
//! - Orphan / empty / invalid `CREWMOOR_RATTLE_AUTHORITY*` env vars
//! - SHA-256 mismatch, symlink, FIFO, directory, non-ELF, oversized, and non-executable rejection
//! - Bad handshake magic/version/capabilities, truncated frames, trailing bytes,
//!   non-zero exit codes, and deadline timeouts (zero zombies)
//! - Complete wire codec encoder/decoder round-trip and invalid-tag rejection
//! - All `RattleAuthorityError` formatting + source chains and `AuthorityDispatcher` modes
//! - Live `enforce` and `shadow` runtime execution when `CREWMOOR_RATTLE_AUTHORITY` is set

use crewmoor::authority::RattleAuthorityError;
use crewmoor::authority::client::{RattleAuthorityClient, run_child_one_shot};
use crewmoor::authority::codec::{
    self, Decoder, MAX_FRAME_LEN, encode_batch_request, ensure_parity_eq, normalize_sha256,
    unwrap_response_body, validate_handshake_ack,
};
use crewmoor::authority::runtime::{self, AuthorityDispatcher, AuthorityMode, ResolvedConfig};
use crewmoor::authority::sha256::Sha256;
use crewmoor::authority::spawn::{
    MAX_AUTHORITY_BINARY_BYTES, hash_file_sha256, spawn_authority_process,
};
use crewmoor::decisions::capability_matrix::{
    self as dc, CapabilityMatrix, CapsCompactAdmission, CapsCompactAdmissionFacts,
    CapsReconcileFacts, CapsReconcileVerdict, ContextMeter, DeliveryGuardFacts,
    DeliveryGuardVerdict, EndpointIdentity, IdleGate, IntakeIdempotency, ResendAdmission,
    ResendAdmissionFacts, SessionIntegrity, ToolPolicyHost, UniversalConfigError,
    UniversalConfigFacts, UniversalTeamError, UniversalTeamFacts,
};
use crewmoor::decisions::journal_repair::{
    self as dj, BlockedQuarantineAction, RepairDecisionFacts, RepairVerdict, Span,
};
use crewmoor::decisions::lifecycle::{
    self as dl, AgentKind, BindingFacts, CompactAdmission, CompactAdmissionFacts, CompactErrorKind,
    ConfigCrossFieldError, ConfigFacts, FilePresence, OperateCommand, Phase, RuntimeKind,
    TeamFacts,
};
use crewmoor::decisions::message_protocol::{
    self as dm, CliDisplayKind, ReceiptStatus, ReconcileFacts, ReconcileVerdict, SendOutcome,
    TerminateReason, TicketBatchPlan,
};
use crewmoor::decisions::policy_kernel::{
    self as dp, CommandEvalFacts, ManagedTool, PathSeg, SessionAdmissionFacts, SessionHost,
};
use std::error::Error as _;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[test]
fn sha256_matches_nist_fips_vectors_and_normalizer_rejects_bad_hex() {
    let mut empty = Sha256::default();
    empty.update(b"");
    assert_eq!(
        empty.finalize_hex(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let mut abc = Sha256::new();
    abc.update(b"abc");
    assert_eq!(
        abc.finalize_hex(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // 56-byte NIST vector exercises two-block padding overflow (buf_len == 57 > 56).
    let mut nist56 = Sha256::new();
    nist56.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
    assert_eq!(
        nist56.finalize_hex(),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    // 128-byte input exercises full-block streaming compression.
    let mut multi = Sha256::new();
    multi.update(&[b'a'; 128]);
    assert_eq!(multi.finalize_hex().len(), 64);

    let dir = tempfile::tempdir().unwrap();
    let sample = dir.path().join("sample.bin");
    fs::write(&sample, b"abc").unwrap();
    assert_eq!(
        hash_file_sha256(&sample).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert!(normalize_sha256("not-hex").is_err());
    assert_eq!(normalize_sha256(&"AB".repeat(32)).unwrap(), "ab".repeat(32));
}

#[test]
fn env_resolution_fails_closed_on_orphan_empty_non_utf8_and_invalid_mode() {
    let rust = runtime::resolve_env_values(None, None, None).unwrap();
    assert_eq!(rust.mode, AuthorityMode::Rust);
    assert!(rust.client.is_none());

    let non_utf8 = OsString::from_vec(vec![0xff]);
    assert!(runtime::resolve_env_values(None, Some(OsString::from("a".repeat(64))), None).is_err());
    assert!(runtime::resolve_env_values(None, None, Some(OsString::from("enforce"))).is_err());
    assert!(runtime::resolve_env_values(Some(OsString::from("  ")), None, None).is_err());
    assert!(
        runtime::resolve_env_values(
            Some(OsString::from("/bin/true")),
            Some(OsString::from("  ")),
            None,
        )
        .is_err()
    );
    assert!(
        runtime::resolve_env_values(
            Some(OsString::from("/bin/true")),
            Some(non_utf8.clone()),
            None,
        )
        .is_err()
    );
    assert!(
        runtime::resolve_env_values(Some(OsString::from("/bin/true")), None, Some(non_utf8))
            .is_err()
    );
    assert!(
        runtime::resolve_env_values(
            Some(OsString::from("/bin/true")),
            Some(OsString::from("short")),
            None,
        )
        .is_err()
    );
    assert!(
        runtime::resolve_env_values(
            Some(OsString::from("/bin/true")),
            None,
            Some(OsString::from("bogus")),
        )
        .is_err()
    );

    let enforce = runtime::resolve_env_values(
        Some(OsString::from("/bin/true")),
        None,
        Some(OsString::from("enforce")),
    )
    .unwrap();
    assert_eq!(enforce.mode, AuthorityMode::Enforce);

    let shadow = runtime::resolve_env_values(
        Some(OsString::from("/bin/true")),
        Some(OsString::from("a".repeat(64))),
        Some(OsString::from("shadow")),
    )
    .unwrap();
    assert_eq!(shadow.mode, AuthorityMode::Shadow);
    assert!(shadow.client.is_some());
}

#[cfg(target_os = "linux")]
#[test]
fn sealed_spawn_rejects_dir_symlink_fifo_non_elf_oversized_bad_sha_and_non_exec() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        spawn_authority_process(dir.path(), None),
        Err(RattleAuthorityError::NotRegularFile { .. })
    ));
    assert!(matches!(
        spawn_authority_process(Path::new(OsStr::from_bytes(b"/tmp/\0bad")), None),
        Err(RattleAuthorityError::NotRegularFile { .. })
    ));
    assert!(matches!(
        spawn_authority_process(&dir.path().join("does-not-exist"), None),
        Err(RattleAuthorityError::Io(_))
    ));

    let script = dir.path().join("script.sh");
    fs::write(&script, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        spawn_authority_process(&script, None),
        Err(RattleAuthorityError::NotElfBinary { .. })
    ));

    let tiny = dir.path().join("tiny.elf");
    fs::write(&tiny, b"\x7fE").unwrap();
    fs::set_permissions(&tiny, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        spawn_authority_process(&tiny, None),
        Err(RattleAuthorityError::NotElfBinary { .. })
    ));

    let link = dir.path().join("link.elf");
    symlink(&script, &link).unwrap();
    assert!(matches!(
        spawn_authority_process(&link, None),
        Err(RattleAuthorityError::NotRegularFile { .. })
    ));

    check_fifo_oversized_and_elf_checks(dir.path());
}

#[cfg(target_os = "linux")]
fn check_fifo_oversized_and_elf_checks(dir: &Path) {
    let fifo = dir.join("pipe.fifo");
    let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(status.success());
    assert!(matches!(
        spawn_authority_process(&fifo, None),
        Err(RattleAuthorityError::NotRegularFile { .. })
    ));

    let huge = dir.join("huge.elf");
    let file = File::create(&huge).unwrap();
    file.set_len(MAX_AUTHORITY_BINARY_BYTES + 1).unwrap();
    assert!(matches!(
        spawn_authority_process(&huge, None),
        Err(RattleAuthorityError::ProtocolViolation(_))
    ));

    let fake_elf = dir.join("fake.elf");
    fs::write(&fake_elf, b"\x7fELFtruncated").unwrap();
    fs::set_permissions(&fake_elf, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(
        spawn_authority_process(&fake_elf, None),
        Err(RattleAuthorityError::SpawnFailed { .. })
    ));

    fs::set_permissions(&fake_elf, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(
        spawn_authority_process(&fake_elf, Some(&"0".repeat(64))),
        Err(RattleAuthorityError::Sha256Mismatch { .. })
    ));

    // Exact matching SHA-256 passes memfd sealing and fails closed at kernel execve (ENOEXEC).
    let good_sha = hash_file_sha256(&fake_elf).unwrap();
    assert!(matches!(
        spawn_authority_process(&fake_elf, Some(&good_sha)),
        Err(RattleAuthorityError::SpawnFailed { .. })
    ));
}

#[test]
fn protocol_validation_errors_and_client_dispatcher_fail_closed() {
    let good_ack = [b'C', b'M', b'R', b'K', 4, 0, 0x1F, 0x00];
    assert!(validate_handshake_ack(&good_ack).is_ok());

    let mut bad_magic = good_ack;
    bad_magic[0] = b'X';
    assert!(validate_handshake_ack(&bad_magic).is_err());

    let mut bad_ver = good_ack;
    bad_ver[4] = 9;
    assert!(validate_handshake_ack(&bad_ver).is_err());

    let mut bad_caps = good_ack;
    bad_caps[6] = 0x01;
    assert!(validate_handshake_ack(&bad_caps).is_err());

    assert!(encode_batch_request(&vec![0u8; MAX_FRAME_LEN], 1).is_err());
    assert!(unwrap_response_body(&[0], 1).is_err());
    assert!(unwrap_response_body(&[2, 0, 1], 1).is_err());
    assert_eq!(unwrap_response_body(&[1, 0, 7], 1).unwrap(), &[7]);
    assert!(ensure_parity_eq(&true, &true, "op").is_ok());
    assert!(matches!(
        ensure_parity_eq(&true, &false, "op"),
        Err(RattleAuthorityError::ShadowMismatch { .. })
    ));

    let client = RattleAuthorityClient::with_timeout(
        PathBuf::from("/nonexistent/authority"),
        Some("a".repeat(64)),
        Duration::from_millis(250),
    );
    assert_eq!(client.path(), Path::new("/nonexistent/authority"));
    assert_eq!(client.expected_sha256(), Some("a".repeat(64).as_str()));
    assert_eq!(client.timeout(), Duration::from_millis(250));
    assert!(client.execute_batch(&vec![0u8; MAX_FRAME_LEN], 1).is_err());
    assert!(client.execute_batch(&[0x10, 0], 1).is_err());
    assert!(client.call_single(&[0x10, 0], codec::dec_bool).is_err());

    assert!(AuthorityDispatcher::with_client(AuthorityMode::Rust, client.clone()).is_err());
    let enf = AuthorityDispatcher::with_client(AuthorityMode::Enforce, client.clone()).unwrap();
    let enf_res = enf.dispatch("op", &[0x10, 0], || true, codec::dec_bool);
    assert!(enf_res.is_err());
    let shd = AuthorityDispatcher::with_client(AuthorityMode::Shadow, client).unwrap();
    let shd_res = shd.dispatch("op", &[0x10, 0], || true, codec::dec_bool);
    assert!(shd_res.is_err());
    let broken = AuthorityDispatcher::from_resolved(ResolvedConfig {
        mode: AuthorityMode::Enforce,
        client: None,
    });
    let broken_res = broken.dispatch("op", &[0x10, 0], || true, codec::dec_bool);
    assert!(broken_res.is_err());

    verify_error_display_and_sources();
}

fn verify_error_display_and_sources() {
    let errors = [
        RattleAuthorityError::NotRegularFile {
            path: PathBuf::from("/tmp/x"),
        },
        RattleAuthorityError::NotElfBinary {
            path: PathBuf::from("/tmp/x"),
        },
        RattleAuthorityError::InvalidExpectedSha256 {
            detail: "bad".into(),
        },
        RattleAuthorityError::Sha256Mismatch {
            path: PathBuf::from("/tmp/x"),
            expected: "a".into(),
            actual: "b".into(),
        },
        RattleAuthorityError::SpawnFailed {
            path: PathBuf::from("/tmp/x"),
            source: io::Error::from(io::ErrorKind::PermissionDenied),
        },
        RattleAuthorityError::Timeout {
            timeout: Duration::from_millis(5),
        },
        RattleAuthorityError::ProtocolViolation("bad".into()),
        RattleAuthorityError::ShadowMismatch {
            op: "op".into(),
            detail: "diff".into(),
        },
        RattleAuthorityError::from(io::Error::from(io::ErrorKind::BrokenPipe)),
    ];
    for err in &errors {
        assert!(!err.to_string().is_empty());
    }
    assert!(errors[0].source().is_none());
    assert!(errors[4].source().is_some());
    assert!(errors[8].source().is_some());
}

#[test]
fn wire_decoders_cover_all_valid_and_invalid_tags() {
    let mut name_buf = Vec::new();
    assert!(codec::enc_is_reserved_core_team_name(&mut name_buf, &[b'a'; 257]).is_err());
    assert!(Decoder::new(&[]).take_u8().is_err());
    assert!(Decoder::new(&[2]).take_bool().is_err());
    assert!(!Decoder::new(&[0]).take_bool().unwrap());
    assert!(Decoder::new(&[1]).take_bool().unwrap());
    let mut d = Decoder::new(&[1, 0]);
    assert_eq!(codec::dec_u8(&mut d).unwrap(), 1);
    assert!(d.ensure_eof().is_err());

    assert!(Phase::from_tag(0).is_some());
    assert!(Phase::from_tag(99).is_none());
    assert!(codec::dec_stop_path(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_stop_path(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_operate_action(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_operate_action(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_stop_finish_action(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_stop_finish_action(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_tab_rename_decision(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_tab_rename_decision(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_post_stop_cleanup(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_post_stop_cleanup(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_config_error(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_config_error(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_team_error(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_team_error(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_binding_verdict(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_binding_verdict(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_compact_admission(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_compact_admission(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_compact_failure_class(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_compact_failure_class(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_outcome_mapping(&mut Decoder::new(&[0, 0])).is_ok());
    assert!(codec::dec_outcome_mapping(&mut Decoder::new(&[99, 0])).is_err());
    assert!(codec::dec_outcome_mapping(&mut Decoder::new(&[0, 99])).is_err());
    assert!(codec::dec_receipt_category(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_receipt_category(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_timeline_state(&mut Decoder::new(&[1, 0, 1, 0, 0])).is_ok());
    assert!(codec::dec_timeline_state(&mut Decoder::new(&[1, 99, 1, 0, 0])).is_err());
    assert!(codec::dec_timeline_state(&mut Decoder::new(&[1, 0, 1, 0, 99])).is_err());
    assert!(codec::dec_query_reply_mode(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_query_reply_mode(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_ticket_batch_plan(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_ticket_batch_plan(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_reconcile_verdict(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_reconcile_verdict(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_feedback_action(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_feedback_action(&mut Decoder::new(&[99])).is_err());
    verify_policy_kernel_codec_tags();
}

fn verify_policy_kernel_codec_tags() {
    let mut buf = Vec::new();
    assert!(codec::enc_decode_ansi_c(&mut buf, &[b'a'; 16_385]).is_err());
    assert!(codec::enc_normalize_lexical_path(&mut buf, &[b'a'; 16_385]).is_err());
    assert!(codec::enc_classify_managed_tool(&mut buf, &[b'a'; 257]).is_err());
    assert!(
        codec::enc_classify_wrapper_option(&mut buf, ManagedTool::Env, &[b'a'; 16_385]).is_err()
    );
    assert!(codec::enc_classify_cargo_arg(&mut buf, &[b'a'; 16_385]).is_err());
    assert!(codec::enc_classify_env_assignment(&mut buf, &[b'a'; 16_385]).is_err());
    assert!(codec::enc_classify_npm_subcommand(&mut buf, &[b'a'; 257]).is_err());
    assert!(codec::dec_ansi_result(&mut Decoder::new(&[0, 2, 0, b'o', b'k'])).is_ok());
    assert!(codec::dec_ansi_result(&mut Decoder::new(&[1])).is_ok());
    assert!(codec::dec_ansi_result(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_lexical_path_result(&mut Decoder::new(&[0, 1, 0, b'/'])).is_ok());
    assert!(codec::dec_lexical_path_result(&mut Decoder::new(&[1])).is_ok());
    assert!(codec::dec_lexical_path_result(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_managed_tool(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_managed_tool(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_wrapper_option(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_wrapper_option(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_cargo_arg_class(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_cargo_arg_class(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_env_assign_class(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_env_assign_class(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_command_verdict(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_command_verdict(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_session_admission(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_session_admission(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_npm_subcommand(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_npm_subcommand(&mut Decoder::new(&[99])).is_err());
    let mut seg_buf = Vec::new();
    codec::enc_normalize_path_segments(
        &mut seg_buf,
        &[
            PathSeg::Empty,
            PathSeg::Dot,
            PathSeg::DotDot,
            PathSeg::Name(7),
        ],
    )
    .unwrap();
    assert!(codec::dec_path_segments(&mut Decoder::new(&[1, 0, 0, 0, 0, 0])).is_ok());
    assert!(codec::dec_path_segments(&mut Decoder::new(&[1, 0])).is_err());
    for tag in 0..=4 {
        let _ = dp::AnsiDecodeError::from_tag(tag);
        let _ = dp::PathNormError::from_tag(tag);
        let _ = SessionHost::from_tag(tag);
    }
    for bad_ansi in [
        b"$'\\'".as_slice(),
        b"$'\\c'",
        b"$'\\c\xff'",
        b"$'\\x'",
        b"$'\\x00'",
        b"$'\\u0000'",
        b"$'\\uD800'",
        b"$'\0'",
    ] {
        assert!(dp::decode_ansi_c(bad_ansi).is_err());
    }
    verify_journal_repair_codec_tags();
}

fn verify_journal_repair_codec_tags() {
    let mut buf = Vec::new();
    let huge = vec![b'x'; codec::MAX_JOURNAL_LINE_LEN + 1];
    assert!(codec::enc_scan_object_spans(&mut buf, &huge).is_err());
    assert!(codec::enc_has_rejection_fragment(&mut buf, &huge).is_err());
    assert!(
        codec::enc_compute_unrecovered_gaps(&mut buf, codec::MAX_JOURNAL_LINE_LEN + 1, &[])
            .is_err()
    );
    assert!(codec::dec_spans(&mut Decoder::new(&[1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0])).is_ok());
    assert!(codec::dec_spans(&mut Decoder::new(&[0xff, 0xff, 0x01, 0x00])).is_err());
    assert!(codec::dec_repair_verdict(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_repair_verdict(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_blocked_quarantine_action(&mut Decoder::new(&[1])).is_ok());
    assert!(codec::dec_blocked_quarantine_action(&mut Decoder::new(&[99])).is_err());
    for tag in 0..=3 {
        let _ = RepairVerdict::from_tag(tag);
        let _ = BlockedQuarantineAction::from_tag(tag);
    }
    assert!(dj::compute_unrecovered_gaps(4, &[Span { start: 2, end: 5 }]).is_none());
    assert!(dj::compute_unrecovered_gaps(4, &[Span { start: 2, end: 2 }]).is_none());
    verify_capability_matrix_codec_tags();
}

fn verify_capability_matrix_codec_tags() {
    assert!(codec::dec_caps_compact_admission(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_caps_compact_admission(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_resend_admission(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_resend_admission(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_caps_reconcile_verdict(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_caps_reconcile_verdict(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_delivery_guard_verdict(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_delivery_guard_verdict(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_universal_config_error(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_universal_config_error(&mut Decoder::new(&[99])).is_err());
    assert!(codec::dec_universal_team_error(&mut Decoder::new(&[0])).is_ok());
    assert!(codec::dec_universal_team_error(&mut Decoder::new(&[99])).is_err());
    for tag in 0..=8 {
        let _ = CapsCompactAdmission::from_tag(tag);
        let _ = ResendAdmission::from_tag(tag);
        let _ = CapsReconcileVerdict::from_tag(tag);
        let _ = DeliveryGuardVerdict::from_tag(tag);
        let _ = UniversalConfigError::from_tag(tag);
        let _ = UniversalTeamError::from_tag(tag);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn one_shot_client_happy_path_and_fault_injection() {
    let req = encode_batch_request(&[0x10, 0], 1).unwrap();

    // 0. Valid CMRK frame + clean exit -> Ok.
    let ok_child = spawn_sh(
        "cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\003\\000\\000\\000\\001\\000\\001'",
    );
    assert_eq!(
        run_child_one_shot(ok_child, &req, 1, Duration::from_secs(2)).unwrap(),
        vec![1]
    );

    // 0b. Valid CMRK frame with brief post-output delay exercises wait_child_deadline loop.
    let slow_exit = spawn_sh(
        "cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\003\\000\\000\\000\\001\\000\\000'; sleep 0.02",
    );
    assert_eq!(
        run_child_one_shot(slow_exit, &req, 1, Duration::from_secs(2)).unwrap(),
        vec![0]
    );

    // 1. Missing captured stdio pipes -> ProtocolViolation.
    let no_pipes = Command::new("/bin/true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    assert!(matches!(
        run_child_one_shot(no_pipes, &req, 1, Duration::from_secs(2)),
        Err(RattleAuthorityError::ProtocolViolation(_))
    ));

    // 2. Bad handshake magic -> ProtocolViolation.
    let bad_child = spawn_sh("cat >/dev/null; printf 'BAD!\\004\\000\\037\\000'");
    assert!(matches!(
        run_child_one_shot(bad_child, &req, 1, Duration::from_secs(2)),
        Err(RattleAuthorityError::ProtocolViolation(_))
    ));

    // 3. Invalid response length (< 2) -> ProtocolViolation.
    let bad_len = spawn_sh("cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\001\\000\\000\\000'");
    assert!(matches!(
        run_child_one_shot(bad_len, &req, 1, Duration::from_secs(2)),
        Err(RattleAuthorityError::ProtocolViolation(_))
    ));

    // 4. Truncated response -> Io(UnexpectedEof).
    let trunc = spawn_sh("cat >/dev/null; printf 'CMRK'");
    assert!(matches!(
        run_child_one_shot(trunc, &req, 1, Duration::from_secs(2)),
        Err(RattleAuthorityError::Io(_))
    ));

    // 5. Trailing bytes after valid frame -> ProtocolViolation.
    let trailing = spawn_sh(
        "cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\003\\000\\000\\000\\001\\000\\001X'",
    );
    assert!(matches!(
        run_child_one_shot(trailing, &req, 1, Duration::from_secs(2)),
        Err(RattleAuthorityError::ProtocolViolation(_))
    ));

    // 6. Non-zero exit after valid response -> ProtocolViolation.
    let nz_child = spawn_sh(
        "cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\003\\000\\000\\000\\001\\000\\000'; exit 2",
    );
    assert!(matches!(
        run_child_one_shot(nz_child, &req, 1, Duration::from_secs(2)),
        Err(RattleAuthorityError::ProtocolViolation(_))
    ));

    // 7. Hung subprocess before output -> Timeout and immediate kill+reap.
    let hung = spawn_sh("sleep 5");
    assert!(matches!(
        run_child_one_shot(hung, &req, 1, Duration::from_millis(60)),
        Err(RattleAuthorityError::Timeout { .. })
    ));

    // 8. Hung subprocess after closing stdout -> wait_child_deadline Timeout.
    let hung_exit = spawn_sh(
        "cat >/dev/null; printf 'CMRK\\004\\000\\037\\000\\003\\000\\000\\000\\001\\000\\000'; exec >/dev/null; sleep 5",
    );
    assert!(matches!(
        run_child_one_shot(hung_exit, &req, 1, Duration::from_millis(60)),
        Err(RattleAuthorityError::Timeout { .. })
    ));
}

#[cfg(target_os = "linux")]
fn spawn_sh(script: &str) -> std::process::Child {
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn runtime_live_enforce_and_shadow_entrypoints() {
    let mode = runtime::configured_mode().unwrap();
    let active = runtime::is_active().unwrap();
    assert_eq!(active, mode != AuthorityMode::Rust);

    assert!(runtime::phase_is_stopped(Phase::Stopped).unwrap());
    assert!(runtime::phase_is_uncertain(Phase::UnknownOutcome).unwrap());
    assert!(runtime::can_stop_unstarted(Phase::Prepared, false, false, false).unwrap());
    assert!(!runtime::can_stop_unstarted(Phase::UnknownOutcome, false, false, false).unwrap());
    assert!(runtime::decide_stop_path(Phase::Observed, true, true, true).is_ok());
    assert!(runtime::decide_operate_action(OperateCommand::Inspect, Phase::Observed).is_ok());
    assert!(
        runtime::should_preserve_unknown_outcome(OperateCommand::Stop, Phase::Prepared, true)
            .is_ok()
    );
    assert!(runtime::finish_stop_action(true, true).is_ok());
    assert!(runtime::decide_tui_workspace_owned(false, true, true).is_ok());
    assert!(runtime::tab_owned_by_team(true, true, 1, 1, 0).is_ok());
    assert!(runtime::decide_tab_rename(true, true, false, false).is_ok());
    assert_eq!(runtime::stop_order_priority(false).unwrap(), 0);
    assert!(
        runtime::plan_role_stop_cleanup(true, true, Phase::Stopped, true, AgentKind::Claude)
            .is_ok()
    );
    assert!(runtime::is_reserved_core_team_name(b"tool-policy").unwrap());
    assert!(runtime::is_reserved_core_team_name(&[b'x'; 257]).is_err());

    let cfg = zero_config_facts();
    assert!(runtime::validate_config_cross_fields(cfg).is_ok());
    assert!(runtime::validate_team_cross_fields(zero_team_facts()).is_ok());
    assert!(runtime::decide_binding_status(zero_binding_facts()).is_ok());
    assert!(runtime::decide_compact_admission(zero_compact_facts()).is_ok());
    assert!(runtime::classify_compact_failure(CompactErrorKind::NotStarted).is_ok());

    let mapped = runtime::map_send_outcome(SendOutcome::UnconfirmedHookRefused).unwrap();
    assert_eq!(mapped.cli_display, CliDisplayKind::Unconfirmed);
    assert!(runtime::cli_display_to_receipt_category(CliDisplayKind::Accepted).is_ok());
    let init = runtime::timeline_init().unwrap();
    assert!(runtime::timeline_step(init, ReceiptStatus::ChannelAccepted).is_ok());
    assert!(runtime::decide_query_reply_mode(1, 1, 0, 0).is_ok());
    assert!(runtime::is_antigravity_subagent_facts(true, false, false).is_ok());
    assert!(runtime::decide_pre_invocation_ticket_batch(false, 1, 1, 0, false, false).is_ok());
    assert!(runtime::should_remember_terminated_batch(false, TerminateReason::Unavailable).is_ok());
    assert!(runtime::allow_stale_ticket_batch(false, Some(1), false, false, false).is_ok());
    assert!(
        runtime::pre_invocation_must_refuse_before_forward(
            TicketBatchPlan::RefuseAllAndTerminateFirst
        )
        .unwrap()
    );
    assert!(runtime::decide_reconcile_admissibility(zero_reconcile_facts()).is_ok());
    assert!(runtime::decide_feedback_session_event(true, false, false, false, false).is_ok());
    assert!(AuthorityDispatcher::rust().mode() == AuthorityMode::Rust);

    cover_policy_kernel_runtime_entrypoints();
    cover_journal_repair_runtime_entrypoints();
    cover_capability_matrix_runtime_entrypoints();
    cover_remaining_decision_branches();
}

fn sample_caps() -> CapabilityMatrix {
    CapabilityMatrix {
        session_integrity: SessionIntegrity::PreInvocationAtomic,
        idle_gate: IdleGate::NativeIfIdle,
        tool_policy_host: ToolPolicyHost::FailClosed,
        context_meter: ContextMeter::NativeStepTokens,
        intake_idempotency: IntakeIdempotency::ReceiverDedup,
        endpoint_identity: EndpointIdentity::UnixSocketInode,
        has_delivery_hold_window: true,
        supports_native_working_report: true,
        supports_interactive_compact: true,
    }
}

fn cover_capability_matrix_runtime_entrypoints() {
    let caps = sample_caps();
    assert_eq!(
        runtime::decide_compact_admission_by_caps(CapsCompactAdmissionFacts {
            caps,
            container_busy: false,
            hook_reports_idle: true,
            native_reported: true,
            native_reports_idle: true,
            native_reports_done: false,
        })
        .unwrap(),
        CapsCompactAdmission::AllowNativeIfIdle
    );
    assert_eq!(
        runtime::decide_resend_admission_by_caps(ResendAdmissionFacts {
            caps,
            explicit_operator_request: true,
            has_receipt_idempotency_key: true,
            previous_delivery_unconfirmed: true,
        })
        .unwrap(),
        ResendAdmission::AllowExplicitDedupResend
    );
    assert_eq!(
        runtime::decide_reconcile_by_caps(CapsReconcileFacts {
            caps,
            now_ms: 100_000,
            created_ms: 10_000,
            expires_ms: 200_000,
            required_wait_ms: 65_000,
            native_reports_idle_or_done: true,
            hook_reports_idle: false,
            has_active_invocation: true,
            invocation_received_ms: 20_000,
            latest_stop_non_idle: false,
        })
        .unwrap(),
        CapsReconcileVerdict::AllowNativeIdle
    );
    assert_eq!(
        runtime::decide_delivery_guard_by_caps(DeliveryGuardFacts {
            caps,
            pre_submit_verified: true,
            session_unchanged: true,
            endpoint_verified: true,
        })
        .unwrap(),
        DeliveryGuardVerdict::AtomicPreInvocation
    );
    assert_eq!(
        runtime::validate_universal_config_facts(UniversalConfigFacts {
            agent: AgentKind::Codex,
            has_opencode_options: false,
            trust_cwd: true,
            has_explicit_settings_arg: false,
            has_auto_compact_override: false,
            has_host_spec: true,
            host_spec_matches_runtime: true,
        })
        .unwrap(),
        UniversalConfigError::Ok
    );
    assert_eq!(
        runtime::validate_universal_team_facts(UniversalTeamFacts {
            total_role_count: 2,
            distinct_role_count: 2,
            dispatcher_in_roles: true,
            host_spec_matches_runtime: true,
            all_roles_host_placement_match_runtime: true,
        })
        .unwrap(),
        UniversalTeamError::Ok
    );
    assert_eq!(
        dc::decide_resend_admission_by_caps(ResendAdmissionFacts {
            caps: CapabilityMatrix {
                intake_idempotency: IntakeIdempotency::AtMostOnce,
                ..caps
            },
            explicit_operator_request: true,
            has_receipt_idempotency_key: true,
            previous_delivery_unconfirmed: true,
        }),
        ResendAdmission::DenyAtMostOnce
    );
}

fn cover_journal_repair_runtime_entrypoints() {
    let line = b"bad{\"a\":1}tail";
    let spans = runtime::scan_object_spans(line).unwrap();
    assert_eq!(spans, vec![Span { start: 3, end: 10 }]);
    let gaps = runtime::compute_unrecovered_gaps(line.len(), &spans).unwrap();
    assert_eq!(
        gaps,
        vec![Span { start: 0, end: 3 }, Span { start: 10, end: 14 }]
    );
    assert!(runtime::compute_unrecovered_gaps(4, &[Span { start: 3, end: 2 }]).is_err());
    assert!(
        runtime::has_rejection_fragment(b"{\"received_ms\":1,\"source\":\"session-rejec").unwrap()
    );
    assert!(
        !runtime::has_rejection_fragment(
            b"{\"received_ms\":1,\"source\":\"native-hook\",\"native\":{\"source\":\"s"
        )
        .unwrap()
    );
    assert_eq!(
        runtime::decide_repair_verdict(RepairDecisionFacts {
            has_corrupt_fragments: true,
            has_rejection_flag: false,
            has_recovered_hook_rejection: false,
            any_unrecovered_has_rejection_fragment: true,
        })
        .unwrap(),
        RepairVerdict::BlockedRejectionFragment
    );
    assert_eq!(
        runtime::decide_blocked_quarantine_action(true).unwrap(),
        BlockedQuarantineAction::ReuseExisting
    );
}

fn cover_policy_kernel_runtime_entrypoints() {
    assert_eq!(
        runtime::decode_ansi_c(b"$'test'").unwrap(),
        Ok(b"test".to_vec())
    );
    assert_eq!(
        runtime::normalize_path_segments(&[PathSeg::Name(2), PathSeg::DotDot, PathSeg::Name(3)])
            .unwrap(),
        vec![3]
    );
    assert_eq!(
        runtime::normalize_lexical_path(b"/a/./b/../c").unwrap(),
        Ok(b"/a/c".to_vec())
    );
    assert_eq!(
        runtime::classify_managed_tool(b"cargo").unwrap(),
        ManagedTool::Cargo
    );
    assert_eq!(
        runtime::classify_wrapper_option(ManagedTool::Shell, b"--norc").unwrap(),
        dp::WrapperOption::Flag1
    );
    assert_eq!(
        runtime::classify_cargo_arg(b"-C.").unwrap(),
        dp::CargoArgClass::DisqualifyingFlag1
    );
    assert_eq!(
        runtime::classify_env_assignment(b"CARGO_ALIAS_X=test").unwrap(),
        dp::EnvAssignClass::CargoAlias
    );
    assert_eq!(
        runtime::classify_npm_subcommand(b"t").unwrap(),
        dp::NpmSubcommand::Test
    );
    assert_eq!(
        runtime::decide_command_verdict(CommandEvalFacts {
            raw_matches_allow: true,
            raw_matches_skip_source: false,
            normalized_matches_entry: true,
            has_cargo_disqualifying_flag: true,
            has_cargo_alias_env: false,
            is_managed_tool: true,
            has_unknown_flag: false,
            has_dynamic_expansion: false,
            has_multiple_stdin_redirects: false,
            has_non_stdin_fd_decoy: false,
            has_shell_control_bypass: false,
            strict_unresolved: false,
        })
        .unwrap(),
        dp::CommandVerdict::DenyEntry
    );
    assert_eq!(
        runtime::decide_session_admission(SessionAdmissionFacts {
            host: SessionHost::Codex,
            store_has_codex_bindings: true,
            binding_found: true,
            binding_ended: false,
            directory_matches: true,
            workspace_matches: true,
            cross_tree_or_inherited: false,
            has_agent_id: true,
            has_rules: true,
            has_policy: true,
            has_unsupported_workspace: false,
        })
        .unwrap(),
        dp::SessionAdmission::DenySubagent
    );
}

fn zero_config_facts() -> ConfigFacts {
    ConfigFacts {
        runtime: RuntimeKind::Tui,
        agent: AgentKind::Codex,
        has_app: false,
        has_app_target: false,
        has_host: false,
        host_has_workspace_id: false,
        has_workspace_label: false,
        has_team_workspace: false,
        has_team_project: false,
        app_has_space_id: false,
        has_opencode_options: false,
        has_feedback_instance: false,
        trust_cwd: false,
        has_explicit_settings_arg: false,
        has_auto_compact_override: false,
        team_name_reserved_for_core: false,
    }
}

fn zero_team_facts() -> TeamFacts {
    TeamFacts {
        runtime: RuntimeKind::Tui,
        has_host: true,
        has_app_target: false,
        total_role_count: 2,
        distinct_role_count: 2,
        dispatcher_in_roles: true,
        any_role_has_tab_id: false,
        has_workspace_label: false,
        team_name_reserved_for_core: false,
    }
}

fn zero_binding_facts() -> BindingFacts {
    BindingFacts {
        is_dispatcher: false,
        binding_file: FilePresence::Missing,
        binding_ref: FilePresence::Missing,
        ref_target_matches: false,
        team_matches: false,
        config_peers_match: false,
        dispatcher_context_ok: false,
        dispatcher_has_handle: false,
        dispatcher_handle_matches: false,
        dispatcher_session_ok: false,
        dispatcher_opencode_ok: false,
        worker_context_ok: false,
        worker_has_handle: false,
        worker_handle_matches: false,
        worker_session_ok: false,
        worker_opencode_ok: false,
    }
}

fn zero_compact_facts() -> CompactAdmissionFacts {
    CompactAdmissionFacts {
        runtime: RuntimeKind::Tui,
        agent: AgentKind::Claude,
        container_busy: false,
        hook_reports_idle: true,
        core_reported: false,
        core_reports_idle: false,
        core_reports_done: false,
    }
}

fn zero_reconcile_facts() -> ReconcileFacts {
    ReconcileFacts {
        now_ms: 50,
        created_ms: 0,
        expires_ms: 100,
        required_wait_ms: 10,
        is_core_runtime: false,
        core_reports_idle_or_done: false,
        tui_reports_idle: false,
        has_active_invocation: false,
        invocation_received_ms: 0,
        latest_stop_non_idle: false,
    }
}

fn cover_remaining_decision_branches() {
    let base = zero_config_facts();
    assert_eq!(
        dl::validate_config_cross_fields(ConfigFacts {
            runtime: RuntimeKind::Core,
            team_name_reserved_for_core: true,
            ..base
        }),
        ConfigCrossFieldError::ReservedCoreTeamName
    );
    assert_eq!(
        dl::validate_config_cross_fields(ConfigFacts {
            has_host: true,
            has_app: true,
            ..base
        }),
        ConfigCrossFieldError::HostAndAppConflict
    );
    assert_eq!(
        dl::validate_config_cross_fields(ConfigFacts {
            runtime: RuntimeKind::Core,
            has_host: true,
            ..base
        }),
        ConfigCrossFieldError::HostRequiresTui
    );
    assert_eq!(
        dl::validate_config_cross_fields(ConfigFacts {
            runtime: RuntimeKind::Tui,
            has_app: true,
            ..base
        }),
        ConfigCrossFieldError::AppRequiresCore
    );
    assert_eq!(
        dl::validate_config_cross_fields(ConfigFacts {
            has_auto_compact_override: true,
            agent: AgentKind::Claude,
            ..base
        }),
        ConfigCrossFieldError::AutoCompactRequiresAntigravity
    );
    assert_eq!(
        dl::decide_compact_admission(CompactAdmissionFacts {
            runtime: RuntimeKind::Core,
            agent: AgentKind::Claude,
            hook_reports_idle: true,
            core_reported: true,
            core_reports_done: true,
            ..zero_compact_facts()
        }),
        CompactAdmission::AllowCoreSendHookVerified
    );
    assert_eq!(
        dl::decide_compact_admission(CompactAdmissionFacts {
            runtime: RuntimeKind::Core,
            agent: AgentKind::Claude,
            hook_reports_idle: true,
            core_reported: true,
            ..zero_compact_facts()
        }),
        CompactAdmission::DenyCoreNotIdle
    );
    assert_eq!(
        dl::decide_binding_status(BindingFacts {
            binding_file: FilePresence::Present,
            binding_ref: FilePresence::Missing,
            ..zero_binding_facts()
        }),
        dl::BindingVerdict::Partial
    );
    assert_eq!(
        dm::decide_pre_invocation_ticket_batch(false, 1, 0, 0, false, false),
        TicketBatchPlan::RefuseAllAndTerminateFirst
    );
    assert_eq!(
        dm::decide_reconcile_admissibility(ReconcileFacts {
            latest_stop_non_idle: true,
            ..zero_reconcile_facts()
        }),
        ReconcileVerdict::DenyNotIdleOrActiveInvocation
    );
    assert_eq!(
        dm::decide_reconcile_admissibility(ReconcileFacts {
            is_core_runtime: true,
            core_reports_idle_or_done: false,
            ..zero_reconcile_facts()
        }),
        ReconcileVerdict::DenyNotIdleOrActiveInvocation
    );
}

#[cfg(target_os = "linux")]
#[test]
fn wired_paths_fail_closed_under_broken_authority_env() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let reg = base.join("reg");
    let broken_bin = base.join("missing-authority.elf");
    let broken = broken_bin.to_str().unwrap();

    verify_hook_paths_fail_closed(&base, &reg, broken);
    verify_message_paths_fail_closed(&base, &reg, broken);
}

#[cfg(target_os = "linux")]
fn verify_hook_paths_fail_closed(base: &Path, reg: &Path, broken: &str) {
    use crewmoor::config::AgentKind as CfgAgent;
    use crewmoor::feedback;

    let agy_ctx = feedback::register(
        reg,
        feedback::Registration {
            team: "alpha".into(),
            role: "worker".into(),
            task: "t1".into(),
            cwd: base.to_path_buf(),
            agent: CfgAgent::Antigravity,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some("conv-1".into()),
        },
    )
    .unwrap();
    // 1. PreInvocation --deliver fails closed on broken authority (no silent fallback).
    let deliver_in = serde_json::json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-1",
        "rootConversationId": "conv-1",
        "lastUserInput": "hello"
    });
    let out1 = run_crewmoor_broken(
        &[
            "feedback",
            "hook",
            "antigravity",
            reg.to_str().unwrap(),
            "--deliver",
        ],
        broken,
        Some(&agy_ctx.instance),
        Some(&serde_json::to_vec(&deliver_in).unwrap()),
    );
    assert!(!out1.status.success());

    // 2. Native antigravity Stop ingest fails closed without recording to journal.
    let stop_in = serde_json::json!({
        "hookEventName": "Stop",
        "conversationId": "conv-1",
        "rootConversationId": "conv-1",
        "cwd": base.to_str().unwrap(),
        "fullyIdle": true
    });
    let out2 = run_crewmoor_broken(
        &[
            "feedback",
            "hook",
            "antigravity",
            reg.to_str().unwrap(),
            "--stop",
        ],
        broken,
        Some(&agy_ctx.instance),
        Some(&serde_json::to_vec(&stop_in).unwrap()),
    );
    let err2 = String::from_utf8_lossy(&out2.stderr);
    assert!(err2.contains("Hook ingest failed"), "{err2}");
    let shown = feedback::show(reg, &agy_ctx.instance).unwrap();
    assert_eq!(shown["events"].as_array().unwrap().len(), 0);

    // 3. Feedback forward classification (classify_forward_target) fails closed.
    let claude_ctx = feedback::register(
        reg,
        feedback::Registration {
            team: "alpha".into(),
            role: "worker2".into(),
            task: "t1".into(),
            cwd: base.to_path_buf(),
            agent: CfgAgent::Claude,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some("sess-c".into()),
        },
    )
    .unwrap();
    let end_in = serde_json::json!({
        "hook_event_name": "SessionEnd",
        "session_id": "sess-c",
        "cwd": base.to_str().unwrap()
    });
    let out3 = run_crewmoor_broken(
        &["feedback", "hook", "claude", reg.to_str().unwrap()],
        broken,
        Some(&claude_ctx.instance),
        Some(&serde_json::to_vec(&end_in).unwrap()),
    );
    let err3 = String::from_utf8_lossy(&out3.stderr);
    assert!(err3.contains("forward unconfirmed"), "{err3}");

    // 4. Feedback journal repair (CMRA v3 //journal_repair) fails closed without silent fallback.
    let repair_journal = reg
        .join("instances")
        .join(&claude_ctx.instance)
        .join("events.jsonl");
    fs::write(&repair_journal, b"corrupt{\"a\":1}\n").unwrap();
    let out4 = run_crewmoor_broken(
        &[
            "feedback",
            "repair",
            reg.to_str().unwrap(),
            &claude_ctx.instance,
        ],
        broken,
        None,
        None,
    );
    assert!(!out4.status.success());
    let err4 = String::from_utf8_lossy(&out4.stderr);
    assert!(err4.contains("authority"), "{err4}");
}

#[cfg(target_os = "linux")]
fn verify_message_paths_fail_closed(base: &Path, reg: &Path, broken: &str) {
    use crewmoor::config::AgentKind as CfgAgent;
    use crewmoor::feedback;

    let disp = feedback::register(
        reg,
        feedback::Registration {
            team: "alpha".into(),
            role: "lead".into(),
            task: "t1".into(),
            cwd: base.to_path_buf(),
            agent: CfgAgent::Codex,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some("s-disp".into()),
        },
    )
    .unwrap();
    let work = feedback::register(
        reg,
        feedback::Registration {
            team: "alpha".into(),
            role: "worker".into(),
            task: "t1".into(),
            cwd: base.to_path_buf(),
            agent: CfgAgent::Codex,
            agent_version: None,
            evidence: feedback::Evidence::Synthetic,
            native_session_id: Some("s-work".into()),
        },
    )
    .unwrap();

    let binding_path = write_minimal_binding(base, reg, &disp, &work);
    let receipts_path = base.join("binding.json.receipts.jsonl");
    let rec1 = serde_json::json!({
        "recorded_ms": 100,
        "team": "alpha",
        "dispatcher_instance": disp.instance,
        "worker_instance": work.instance,
        "id": "m-recorded",
        "from": "lead",
        "to": "worker",
        "delivery": "channel_accepted",
        "transport": "accepted"
    });
    let rec2 = serde_json::json!({
        "recorded_ms": 200,
        "team": "alpha",
        "dispatcher_instance": disp.instance,
        "worker_instance": work.instance,
        "id": "m-reply",
        "from": "worker",
        "to": "lead",
        "reply_to": "m-orphan",
        "delivery": "channel_accepted",
        "transport": "accepted"
    });
    fs::write(&receipts_path, format!("{}\n{}\n", rec1, rec2)).unwrap();

    // 4a. message query on recorded message hits fold_receipt_timeline -> fails closed.
    let q_rec = run_crewmoor_broken(
        &[
            "message",
            "query",
            binding_path.to_str().unwrap(),
            "m-recorded",
        ],
        broken,
        None,
        None,
    );
    assert!(!q_rec.status.success());

    // 4b. message query on orphan reply hits summarize_orphan_replies -> fails closed.
    let q_orp = run_crewmoor_broken(
        &[
            "message",
            "query",
            binding_path.to_str().unwrap(),
            "m-orphan",
        ],
        broken,
        None,
        None,
    );
    assert!(!q_orp.status.success());

    // 5. message send (--compact) hits send_with_receipts / record_outcome / format_send_error_ref -> fails closed.
    let send_msg = serde_json::json!({
        "id": "m-fail",
        "from": "lead",
        "to": "worker",
        "content": "hi"
    });
    let send_out = run_crewmoor_broken(
        &[
            "message",
            "send",
            "--compact",
            binding_path.to_str().unwrap(),
            "-",
        ],
        broken,
        None,
        Some(&serde_json::to_vec(&send_msg).unwrap()),
    );
    assert!(!send_out.status.success());
    let send_err = String::from_utf8_lossy(&send_out.stderr);
    assert!(send_err.contains("authority"), "{send_err}");
}

#[cfg(target_os = "linux")]
fn write_minimal_binding(
    base: &Path,
    reg: &Path,
    disp: &crewmoor::feedback::Context,
    work: &crewmoor::feedback::Context,
) -> PathBuf {
    use crewmoor::config::Runtime;
    use crewmoor::message::{self, Binding, Member, Peer};

    let d_member = Member {
        context: disp.clone(),
        handle: "p-disp".into(),
        host_member: crewmoor::host::spec::HostMemberState::HerdrTui {
            terminal_id: None,
            workspace_id: None,
            process: None,
        },
        native_session: Some("s-disp".into()),
        opencode: None,
    };
    let w_member = Member {
        context: work.clone(),
        handle: "p-work".into(),
        host_member: crewmoor::host::spec::HostMemberState::HerdrTui {
            terminal_id: None,
            workspace_id: None,
            process: None,
        },
        native_session: Some("s-work".into()),
        opencode: None,
    };
    let binding = Binding {
        schema_version: Some(crewmoor::config::CURRENT_SCHEMA_VERSION),
        team: "alpha".into(),
        host_binding: crewmoor::host::spec::HostBindingState::HerdrTui {
            socket_device: 0,
            socket_inode: 0,
        },
        config: message::Config {
            runtime: Runtime::Tui,
            host_spec: Some(crewmoor::host::spec::HostMessageConfig::HerdrTui {}),
            runtime_binary: base.join("herdr"),
            socket: base.join("sock"),
            feedback_registry: reg.to_path_buf(),
            team_config: None,
            worker_constraint: None,
            dispatcher: Peer {
                instance: disp.instance.clone(),
                handle: "p-disp".into(),
                agent_executable: None,
                launch: None,
            },
            worker: Peer {
                instance: work.instance.clone(),
                handle: "p-work".into(),
                agent_executable: None,
                launch: None,
            },
        },
        dispatcher: d_member,
        worker: w_member,
        remote: None,
    };
    let path = base.join("binding.json");
    fs::write(&path, serde_json::to_vec(&binding).unwrap()).unwrap();
    path
}

#[cfg(target_os = "linux")]
fn run_crewmoor_broken(
    args: &[&str],
    broken_authority: &str,
    instance: Option<&str>,
    stdin_bytes: Option<&[u8]>,
) -> std::process::Output {
    use std::io::Write;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_crewmoor"));
    cmd.args(args)
        .env(crewmoor::authority::ENV_AUTHORITY_BIN, broken_authority)
        .env_remove(crewmoor::authority::ENV_AUTHORITY_SHA256)
        .env_remove(crewmoor::authority::ENV_AUTHORITY_MODE)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(inst) = instance {
        cmd.env(crewmoor::feedback::INSTANCE_ENV, inst);
    }
    let mut child = cmd.spawn().unwrap();
    if let Some(bytes) = stdin_bytes {
        child.stdin.take().unwrap().write_all(bytes).unwrap();
    }
    child.wait_with_output().unwrap()
}
