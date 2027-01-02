//! 100% Rust ↔ Rattle (`CMRA` v1) differential parity test suite covering all
//! 18 `//lifecycle` and 12 `//message_protocol` verified decision ops plus
//! multi-op batching.
//!
//! When `CREWMOOR_RATTLE_AUTHORITY` is set, exercises every op against the
//! pinned pure Rattle ELF via `sealed memfd`; when unset, still runs pure-Rust
//! invariant & codec self-checks so default `cargo test` has zero external
//! binary dependency.

use crewmoor::authority::client::RattleAuthorityClient;
use crewmoor::authority::codec::{self, Decoder};
use crewmoor::authority::runtime::{self, AuthorityDispatcher, AuthorityMode};
use crewmoor::decisions::capability_matrix::{
    self, CapabilityMatrix, CapsCompactAdmission, CapsCompactAdmissionFacts, CapsReconcileFacts,
    ContextMeter, DeliveryGuardFacts, DeliveryGuardVerdict, EndpointIdentity, IdleGate,
    IntakeIdempotency, ResendAdmission, ResendAdmissionFacts, SessionIntegrity, ToolPolicyHost,
    UniversalConfigFacts, UniversalTeamFacts,
};
use crewmoor::decisions::journal_repair::{
    self, BlockedQuarantineAction, RepairDecisionFacts, RepairVerdict, Span,
};
use crewmoor::decisions::lifecycle::{
    self, AgentKind, BindingFacts, CompactAdmissionFacts, CompactErrorKind, ConfigFacts,
    FilePresence, OperateCommand, Phase, RuntimeKind, TeamFacts,
};
use crewmoor::decisions::message_protocol::{
    self, BusinessCompletion, CliDisplayKind, ReceiptStatus, ReconcileFacts, SendOutcome,
    TerminateReason, TicketBatchPlan, TimelineState,
};
use crewmoor::decisions::policy_kernel::{
    self, CommandEvalFacts, CommandVerdict, ManagedTool, PathSeg, SessionAdmission,
    SessionAdmissionFacts, SessionHost,
};

const ALL_PHASES: &[Phase] = &[
    Phase::Prepared,
    Phase::ServerRequestIntent,
    Phase::HostConnectIntent,
    Phase::ServerStarted,
    Phase::HostConnected,
    Phase::WorkspaceCreated,
    Phase::TabCreated,
    Phase::AgentRequestIntent,
    Phase::Observed,
    Phase::StopIntent,
    Phase::TargetRemoved,
    Phase::TargetStoppedHostRetained,
    Phase::PartialStop,
    Phase::Stopped,
    Phase::UnknownOutcome,
];

const ALL_OUTCOMES: &[SendOutcome] = &[
    SendOutcome::Accepted,
    SendOutcome::TicketQueued,
    SendOutcome::HookInjected,
    SendOutcome::RejectedAgentBlocked,
    SendOutcome::RejectedNotStarted,
    SendOutcome::RejectedSpawnFailed,
    SendOutcome::RejectedCoreNotSubmitted,
    SendOutcome::RejectedCoreRejected,
    SendOutcome::RejectedJournalCorrupt,
    SendOutcome::RejectedSessionChanged,
    SendOutcome::RejectedSocketChanged,
    SendOutcome::RejectedRoleInvalid,
    SendOutcome::RejectedMessageInvalid,
    SendOutcome::RejectedProcessOrLocationMismatch,
    SendOutcome::RejectedBeforeSubmitOther,
    SendOutcome::UnconfirmedTimeout,
    SendOutcome::UnconfirmedPostSubmitIdentityChanged,
    SendOutcome::UnconfirmedPostSubmitWithdrawn,
    SendOutcome::UnconfirmedHookRefused,
    SendOutcome::UnconfirmedOther,
];

fn active_shadow_dispatcher() -> AuthorityDispatcher {
    let resolved = runtime::resolve_env().unwrap();
    match resolved.client {
        Some(client) => AuthorityDispatcher::with_client(AuthorityMode::Shadow, client).unwrap(),
        None => AuthorityDispatcher::rust(),
    }
}

#[test]
fn lifecycle_phase_and_operate_differential_parity() {
    let disp = active_shadow_dispatcher();
    for &phase in ALL_PHASES {
        check_phase_ops(&disp, phase);
    }
}

fn check_phase_ops(disp: &AuthorityDispatcher, phase: Phase) {
    let mut r1 = Vec::new();
    codec::enc_phase_is_stopped(&mut r1, phase);
    disp.dispatch(
        "phase_is_stopped",
        &r1,
        || lifecycle::phase_is_stopped(phase),
        codec::dec_bool,
    )
    .unwrap();
    let mut r2 = Vec::new();
    codec::enc_phase_is_uncertain(&mut r2, phase);
    disp.dispatch(
        "phase_is_uncertain",
        &r2,
        || lifecycle::phase_is_uncertain(phase),
        codec::dec_bool,
    )
    .unwrap();
    check_stop_and_operate(disp, phase);
}

fn check_stop_and_operate(disp: &AuthorityDispatcher, phase: Phase) {
    for (req, srv, hnd) in [
        (false, false, false),
        (true, false, false),
        (false, true, true),
    ] {
        let mut buf = Vec::new();
        codec::enc_can_stop_unstarted(&mut buf, phase, req, srv, hnd);
        let got = disp
            .dispatch(
                "can_stop_unstarted",
                &buf,
                || lifecycle::can_stop_unstarted(phase, req, srv, hnd),
                codec::dec_bool,
            )
            .unwrap();
        let expected = phase == Phase::Prepared && !req && !srv && !hnd;
        assert_eq!(got, expected);
        let mut buf2 = Vec::new();
        codec::enc_decide_stop_path(&mut buf2, phase, req, srv, hnd);
        disp.dispatch(
            "decide_stop_path",
            &buf2,
            || lifecycle::decide_stop_path(phase, req, srv, hnd),
            codec::dec_stop_path,
        )
        .unwrap();
    }
    check_operate_for_phase(disp, phase);
}

fn check_operate_for_phase(disp: &AuthorityDispatcher, phase: Phase) {
    for cmd in [
        OperateCommand::Inspect,
        OperateCommand::Stop,
        OperateCommand::Invalid,
    ] {
        let mut buf = Vec::new();
        codec::enc_decide_operate_action(&mut buf, cmd, phase);
        disp.dispatch(
            "decide_operate_action",
            &buf,
            || lifecycle::decide_operate_action(cmd, phase),
            codec::dec_operate_action,
        )
        .unwrap();
        for mutated in [false, true] {
            let mut b2 = Vec::new();
            codec::enc_should_preserve_unknown_outcome(&mut b2, cmd, phase, mutated);
            let preserve = disp
                .dispatch(
                    "should_preserve_unknown_outcome",
                    &b2,
                    || lifecycle::should_preserve_unknown_outcome(cmd, phase, mutated),
                    codec::dec_bool,
                )
                .unwrap();
            if cmd == OperateCommand::Invalid {
                assert!(!preserve);
            }
        }
    }
}

#[test]
fn lifecycle_ownership_stop_and_reserved_names_differential_parity() {
    let disp = active_shadow_dispatcher();
    check_finish_and_workspace(&disp);
    check_tabs_and_stop_cleanup(&disp);
    check_reserved_names(&disp);
}

fn check_finish_and_workspace(disp: &AuthorityDispatcher) {
    for (srv, empty) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut buf = Vec::new();
        codec::enc_finish_stop_action(&mut buf, srv, empty);
        disp.dispatch(
            "finish_stop_action",
            &buf,
            || lifecycle::finish_stop_action(srv, empty),
            codec::dec_stop_finish_action,
        )
        .unwrap();
    }
    for (ext, team, matched) in [
        (false, false, false),
        (false, true, false),
        (false, true, true),
        (true, false, true),
        (true, true, true),
    ] {
        let mut buf = Vec::new();
        codec::enc_decide_tui_workspace_owned(&mut buf, ext, team, matched);
        let owned = disp
            .dispatch(
                "decide_tui_workspace_owned",
                &buf,
                || lifecycle::decide_tui_workspace_owned(ext, team, matched),
                codec::dec_bool,
            )
            .unwrap();
        if team && !matched {
            assert!(!owned);
        }
    }
}

fn check_tabs_and_stop_cleanup(disp: &AuthorityDispatcher) {
    for (hr, ht, tot, own, non_t) in [
        (true, true, 1, 1, 0),
        (true, true, 2, 2, 1),
        (true, true, 2, 1, 0),
        (false, true, 1, 1, 0),
    ] {
        let mut buf = Vec::new();
        codec::enc_tab_owned_by_team(&mut buf, hr, ht, tot, own, non_t);
        let ok = disp
            .dispatch(
                "tab_owned_by_team",
                &buf,
                || lifecycle::tab_owned_by_team(hr, ht, tot, own, non_t),
                codec::dec_bool,
            )
            .unwrap();
        if non_t > 0 {
            assert!(!ok);
        }
    }
    check_tab_rename_and_cleanup(disp);
}

fn check_tab_rename_and_cleanup(disp: &AuthorityDispatcher) {
    for (tf, to, sh, nm) in [
        (false, false, false, false),
        (true, false, false, false),
        (true, true, true, false),
        (true, true, false, true),
        (true, true, false, false),
    ] {
        let mut buf = Vec::new();
        codec::enc_decide_tab_rename(&mut buf, tf, to, sh, nm);
        disp.dispatch(
            "decide_tab_rename",
            &buf,
            || lifecycle::decide_tab_rename(tf, to, sh, nm),
            codec::dec_tab_rename_decision,
        )
        .unwrap();
    }
    for is_disp in [false, true] {
        let mut buf = Vec::new();
        codec::enc_stop_order_priority(&mut buf, is_disp);
        disp.dispatch(
            "stop_order_priority",
            &buf,
            || lifecycle::stop_order_priority(is_disp),
            codec::dec_u8,
        )
        .unwrap();
    }
    check_cleanup_cases(disp);
}

fn check_cleanup_cases(disp: &AuthorityDispatcher) {
    for (ok, rec, ph, ctx, ag) in [
        (false, true, Phase::Stopped, true, AgentKind::Codex),
        (true, true, Phase::Observed, true, AgentKind::Antigravity),
        (true, true, Phase::Stopped, true, AgentKind::Codex),
        (
            true,
            true,
            Phase::TargetStoppedHostRetained,
            true,
            AgentKind::OpenCode,
        ),
        (true, false, Phase::Prepared, true, AgentKind::Antigravity),
        (true, true, Phase::Stopped, true, AgentKind::Claude),
    ] {
        let mut buf = Vec::new();
        codec::enc_plan_role_stop_cleanup(&mut buf, ok, rec, ph, ctx, ag);
        disp.dispatch(
            "plan_role_stop_cleanup",
            &buf,
            || lifecycle::plan_role_stop_cleanup(ok, rec, ph, ctx, ag),
            codec::dec_post_stop_cleanup,
        )
        .unwrap();
    }
}

fn check_reserved_names(disp: &AuthorityDispatcher) {
    let cases: &[(&[u8], bool)] = &[
        (b"context", true),
        (b"binding", true),
        (b"tool-policy", true),
        (b"launch", true),
        (b"rotations", true),
        (b"record", true),
        (b"team", true),
        (b"alpha", false),
        (b"", false),
    ];
    for &(name, expected) in cases {
        let mut buf = Vec::new();
        codec::enc_is_reserved_core_team_name(&mut buf, name).unwrap();
        let got = disp
            .dispatch(
                "is_reserved_core_team_name",
                &buf,
                || lifecycle::is_reserved_core_team_name(name),
                codec::dec_bool,
            )
            .unwrap();
        assert_eq!(got, expected);
    }
}

#[test]
fn lifecycle_config_team_binding_and_compact_differential_parity() {
    let disp = active_shadow_dispatcher();
    check_config_and_team_facts(&disp);
    check_binding_and_compact_facts(&disp);
}

fn sample_config_facts() -> ConfigFacts {
    ConfigFacts {
        runtime: RuntimeKind::Core,
        agent: AgentKind::Codex,
        has_app: true,
        has_app_target: false,
        has_host: false,
        host_has_workspace_id: false,
        has_workspace_label: false,
        has_team_workspace: false,
        has_team_project: false,
        app_has_space_id: false,
        has_opencode_options: false,
        has_feedback_instance: true,
        trust_cwd: false,
        has_explicit_settings_arg: false,
        has_auto_compact_override: false,
        team_name_reserved_for_core: false,
    }
}

fn check_config_and_team_facts(disp: &AuthorityDispatcher) {
    let ok = sample_config_facts();
    let mut reserved = ok;
    reserved.team_name_reserved_for_core = true;
    let mut conflict = ok;
    conflict.has_app_target = true;
    let mut auto_bad = ok;
    auto_bad.has_auto_compact_override = true;
    for facts in [ok, reserved, conflict, auto_bad] {
        let mut buf = Vec::new();
        codec::enc_validate_config_cross_fields(&mut buf, facts);
        disp.dispatch(
            "validate_config_cross_fields",
            &buf,
            || lifecycle::validate_config_cross_fields(facts),
            codec::dec_config_error,
        )
        .unwrap();
    }
    check_team_facts(disp);
}

fn check_team_facts(disp: &AuthorityDispatcher) {
    let ok_core = TeamFacts {
        runtime: RuntimeKind::Core,
        has_host: false,
        has_app_target: true,
        total_role_count: 2,
        distinct_role_count: 2,
        dispatcher_in_roles: true,
        any_role_has_tab_id: true,
        has_workspace_label: false,
        team_name_reserved_for_core: false,
    };
    let mut bad_res = ok_core;
    bad_res.team_name_reserved_for_core = true;
    let mut bad_roles = ok_core;
    bad_roles.distinct_role_count = 1;
    for facts in [ok_core, bad_res, bad_roles] {
        let mut buf = Vec::new();
        codec::enc_validate_team_cross_fields(&mut buf, facts);
        disp.dispatch(
            "validate_team_cross_fields",
            &buf,
            || lifecycle::validate_team_cross_fields(facts),
            codec::dec_team_error,
        )
        .unwrap();
    }
}

fn sample_binding_facts() -> BindingFacts {
    BindingFacts {
        is_dispatcher: false,
        binding_file: FilePresence::Present,
        binding_ref: FilePresence::Present,
        ref_target_matches: true,
        team_matches: true,
        config_peers_match: true,
        dispatcher_context_ok: true,
        dispatcher_has_handle: true,
        dispatcher_handle_matches: true,
        dispatcher_session_ok: true,
        dispatcher_opencode_ok: true,
        worker_context_ok: true,
        worker_has_handle: true,
        worker_handle_matches: true,
        worker_session_ok: true,
        worker_opencode_ok: true,
    }
}

fn check_binding_and_compact_facts(disp: &AuthorityDispatcher) {
    let ok = sample_binding_facts();
    let mut no_w_handle = ok;
    no_w_handle.worker_has_handle = false;
    let mut partial = ok;
    partial.binding_ref = FilePresence::Missing;
    let mut unreadable = ok;
    unreadable.binding_file = FilePresence::Unreadable;
    for facts in [ok, no_w_handle, partial, unreadable] {
        let mut buf = Vec::new();
        codec::enc_decide_binding_status(&mut buf, facts);
        disp.dispatch(
            "decide_binding_status",
            &buf,
            || lifecycle::decide_binding_status(facts),
            codec::dec_binding_verdict,
        )
        .unwrap();
    }
    check_compact_cases(disp);
}

fn check_compact_cases(disp: &AuthorityDispatcher) {
    let base = CompactAdmissionFacts {
        runtime: RuntimeKind::Core,
        agent: AgentKind::Codex,
        container_busy: false,
        hook_reports_idle: true,
        core_reported: true,
        core_reports_idle: true,
        core_reports_done: false,
    };
    let mut core_unknown = base;
    core_unknown.core_reports_idle = false;
    let mut core_done = core_unknown;
    core_done.core_reports_done = true;
    let mut opencode = base;
    opencode.agent = AgentKind::OpenCode;
    for facts in [base, core_unknown, core_done, opencode] {
        let mut buf = Vec::new();
        codec::enc_decide_compact_admission(&mut buf, facts);
        disp.dispatch(
            "decide_compact_admission",
            &buf,
            || lifecycle::decide_compact_admission(facts),
            codec::dec_compact_admission,
        )
        .unwrap();
    }
    for kind in [
        CompactErrorKind::NotStarted,
        CompactErrorKind::StateMismatch,
        CompactErrorKind::Blocked,
        CompactErrorKind::TerminalNotFound,
        CompactErrorKind::SpawnError,
        CompactErrorKind::CoreTimeoutConfigError,
        CompactErrorKind::PostWriteError,
        CompactErrorKind::OtherTransportError,
    ] {
        let mut buf = Vec::new();
        codec::enc_classify_compact_failure(&mut buf, kind);
        disp.dispatch(
            "classify_compact_failure",
            &buf,
            || lifecycle::classify_compact_failure(kind),
            codec::dec_compact_failure_class,
        )
        .unwrap();
    }
}

#[test]
fn message_protocol_all_ops_differential_parity() {
    let disp = active_shadow_dispatcher();
    check_send_outcomes_and_timeline(&disp);
    check_antigravity_and_feedback(&disp);
}

fn check_send_outcomes_and_timeline(disp: &AuthorityDispatcher) {
    for &outcome in ALL_OUTCOMES {
        let mut buf = Vec::new();
        codec::enc_map_send_outcome(&mut buf, outcome);
        let mapped = disp
            .dispatch(
                "map_send_outcome",
                &buf,
                || message_protocol::map_send_outcome(outcome),
                codec::dec_outcome_mapping,
            )
            .unwrap();
        let mut b2 = Vec::new();
        codec::enc_cli_display_to_receipt_category(&mut b2, mapped.cli_display);
        let back = disp
            .dispatch(
                "cli_display_to_receipt_category",
                &b2,
                || message_protocol::cli_display_to_receipt_category(mapped.cli_display),
                codec::dec_receipt_category,
            )
            .unwrap();
        assert_eq!(back, mapped.receipt_category);
    }
    check_timeline_and_replies(disp);
}

fn check_timeline_and_replies(disp: &AuthorityDispatcher) {
    let mut b0 = Vec::new();
    codec::enc_timeline_init(&mut b0);
    let mut st = disp
        .dispatch(
            "timeline_init",
            &b0,
            message_protocol::timeline_init,
            codec::dec_timeline_state,
        )
        .unwrap();
    for status in [
        ReceiptStatus::ChannelAccepted,
        ReceiptStatus::Unconfirmed,
        ReceiptStatus::RejectedBeforeSubmit,
        ReceiptStatus::TicketRevoked,
    ] {
        let mut buf = Vec::new();
        codec::enc_timeline_step(&mut buf, st, status);
        st = disp
            .dispatch(
                "timeline_step",
                &buf,
                || message_protocol::timeline_step(st, status),
                codec::dec_timeline_state,
            )
            .unwrap();
        assert!(st.had_accepted);
        assert_eq!(st.business_completion, BusinessCompletion::Unknown);
    }
    check_query_reply_modes(disp);
}

fn check_query_reply_modes(disp: &AuthorityDispatcher) {
    for (od, bod, orp, ord) in [
        (0, 0, 0, 0),
        (0, 0, 1, 1),
        (0, 0, 2, 2),
        (1, 1, 0, 0),
        (2, 0, 0, 0),
    ] {
        let mut buf = Vec::new();
        codec::enc_decide_query_reply_mode(&mut buf, od, bod, orp, ord);
        disp.dispatch(
            "decide_query_reply_mode",
            &buf,
            || message_protocol::decide_query_reply_mode(od, bod, orp, ord),
            codec::dec_query_reply_mode,
        )
        .unwrap();
    }
}

fn check_antigravity_and_feedback(disp: &AuthorityDispatcher) {
    check_subagent_and_batch(disp);
    check_reconcile_and_feedback(disp);
}

fn check_subagent_and_batch(disp: &AuthorityDispatcher) {
    for (p, r, eq) in [
        (false, false, true),
        (true, false, true),
        (false, true, false),
        (false, true, true),
    ] {
        let mut buf = Vec::new();
        codec::enc_is_antigravity_subagent_facts(&mut buf, p, r, eq);
        disp.dispatch(
            "is_antigravity_subagent_facts",
            &buf,
            || message_protocol::is_antigravity_subagent_facts(p, r, eq),
            codec::dec_bool,
        )
        .unwrap();
    }
    for (sub, live, mat, mis, ch, diff) in [
        (false, 0, 0, 0, false, false),
        (false, 2, 1, 1, false, true),
        (false, 2, 1, 1, false, false),
        (false, 2, 2, 0, false, false),
        (true, 1, 1, 0, false, false),
    ] {
        let mut buf = Vec::new();
        codec::enc_decide_pre_invocation_ticket_batch(&mut buf, sub, live, mat, mis, ch, diff);
        let plan = disp
            .dispatch(
                "decide_pre_invocation_ticket_batch",
                &buf,
                || {
                    message_protocol::decide_pre_invocation_ticket_batch(
                        sub, live, mat, mis, ch, diff,
                    )
                },
                codec::dec_ticket_batch_plan,
            )
            .unwrap();
        let mut b2 = Vec::new();
        codec::enc_pre_invocation_must_refuse_before_forward(&mut b2, plan);
        disp.dispatch(
            "pre_invocation_must_refuse_before_forward",
            &b2,
            || message_protocol::pre_invocation_must_refuse_before_forward(plan),
            codec::dec_bool,
        )
        .unwrap();
    }
    check_stale_and_remember(disp);
}

fn check_stale_and_remember(disp: &AuthorityDispatcher) {
    for (sub, reason) in [
        (false, TerminateReason::Unavailable),
        (false, TerminateReason::Refused),
        (true, TerminateReason::Unavailable),
    ] {
        let mut buf = Vec::new();
        codec::enc_should_remember_terminated_batch(&mut buf, sub, reason);
        disp.dispatch(
            "should_remember_terminated_batch",
            &buf,
            || message_protocol::should_remember_terminated_batch(sub, reason),
            codec::dec_bool,
        )
        .unwrap();
    }
    for (sub, inv, mt, ref_, sc) in [
        (false, None, true, true, false),
        (false, Some(0), true, true, false),
        (false, Some(1), false, true, true),
        (true, Some(2), true, false, false),
        (false, None, true, false, false),
    ] {
        let mut buf = Vec::new();
        codec::enc_allow_stale_ticket_batch(&mut buf, sub, inv, mt, ref_, sc);
        disp.dispatch(
            "allow_stale_ticket_batch",
            &buf,
            || message_protocol::allow_stale_ticket_batch(sub, inv, mt, ref_, sc),
            codec::dec_bool,
        )
        .unwrap();
    }
}

fn check_reconcile_and_feedback(disp: &AuthorityDispatcher) {
    let base = ReconcileFacts {
        now_ms: 100_000,
        created_ms: 10_000,
        expires_ms: 200_000,
        required_wait_ms: 65_000,
        is_core_runtime: true,
        core_reports_idle_or_done: true,
        tui_reports_idle: false,
        has_active_invocation: true,
        invocation_received_ms: 20_000,
        latest_stop_non_idle: false,
    };
    let mut expired = base;
    expired.expires_ms = 100_000;
    let mut fresh_inv = base;
    fresh_inv.invocation_received_ms = 99_000;
    let mut tui_ok = base;
    tui_ok.is_core_runtime = false;
    tui_ok.tui_reports_idle = true;
    tui_ok.has_active_invocation = false;
    for facts in [base, expired, fresh_inv, tui_ok] {
        let mut buf = Vec::new();
        codec::enc_decide_reconcile_admissibility(&mut buf, facts);
        disp.dispatch(
            "decide_reconcile_admissibility",
            &buf,
            || message_protocol::decide_reconcile_admissibility(facts),
            codec::dec_reconcile_verdict,
        )
        .unwrap();
    }
    for (hb, mb, en, rm, se) in [
        (true, false, false, true, false),
        (true, false, false, false, false),
        (true, true, false, false, true),
        (false, false, false, false, false),
    ] {
        let mut buf = Vec::new();
        codec::enc_decide_feedback_session_event(&mut buf, hb, mb, en, rm, se);
        disp.dispatch(
            "decide_feedback_session_event",
            &buf,
            || message_protocol::decide_feedback_session_event(hb, mb, en, rm, se),
            codec::dec_feedback_action,
        )
        .unwrap();
    }
}

#[test]
fn one_shot_multi_op_batch_round_trip() {
    let resolved = runtime::resolve_env().unwrap();
    let Some(client) = resolved.client else {
        let _: TimelineState = message_protocol::timeline_init();
        return;
    };
    verify_multi_op_batch(&client);
}

fn verify_multi_op_batch(client: &RattleAuthorityClient) {
    let mut ops = Vec::new();
    codec::enc_can_stop_unstarted(&mut ops, Phase::Prepared, false, false, false);
    codec::enc_map_send_outcome(&mut ops, SendOutcome::RejectedSpawnFailed);
    codec::enc_decide_feedback_session_event(&mut ops, true, false, false, true, false);
    let body = client.execute_batch(&ops, 3).unwrap();
    let mut dec = Decoder::new(&body);
    assert!(dec.take_bool().unwrap());
    let mapped = codec::dec_outcome_mapping(&mut dec).unwrap();
    assert_eq!(mapped.cli_display, CliDisplayKind::RejectedBeforeSubmit);
    let fb = codec::dec_feedback_action(&mut dec).unwrap();
    assert_eq!(
        fb,
        message_protocol::FeedbackForwardAction::RejectLocalOnlySuppressed
    );
    dec.ensure_eof().unwrap();
    assert!(message_protocol::pre_invocation_must_refuse_before_forward(
        TicketBatchPlan::RefuseAllAndTerminateFirst
    ));
}

#[test]
fn policy_kernel_ansi_and_paths_differential_parity() {
    let disp = active_shadow_dispatcher();
    for input in [
        b"$'test'".as_slice(),
        b"$'\\x74\\145\\u0073\\U00000074'",
        b"$'\\cA\\c?\\n\\t\\r\\a\\b\\e\\E\\f\\v\\\\\\'\\\"\\?'",
        b"$'\\xc3\\xa9'",
        b"$'test\\0suffix'",
        b"$'\\xff'",
        b"$'\\qtest'",
        b"bad",
        b"$'unterminated",
    ] {
        let mut buf = Vec::new();
        codec::enc_decode_ansi_c(&mut buf, input).unwrap();
        let _ = disp
            .dispatch(
                "decode_ansi_c",
                &buf,
                || policy_kernel::decode_ansi_c(input),
                codec::dec_ansi_result,
            )
            .unwrap();
    }
    for segs in [
        vec![],
        vec![PathSeg::Empty, PathSeg::Dot, PathSeg::Name(2)],
        vec![
            PathSeg::Name(2),
            PathSeg::Name(3),
            PathSeg::DotDot,
            PathSeg::Name(4),
            PathSeg::Dot,
        ],
        vec![
            PathSeg::DotDot,
            PathSeg::DotDot,
            PathSeg::Name(5),
            PathSeg::DotDot,
        ],
    ] {
        let mut buf = Vec::new();
        codec::enc_normalize_path_segments(&mut buf, &segs).unwrap();
        let once = disp
            .dispatch(
                "normalize_path_segments",
                &buf,
                || policy_kernel::normalize_path_segments(&segs),
                codec::dec_path_segments,
            )
            .unwrap();
        let lifted: Vec<PathSeg> = once.iter().copied().map(PathSeg::Name).collect();
        assert_eq!(policy_kernel::normalize_path_segments(&lifted), once);
    }
    for path in [
        b"/a/b/../c/./d".as_slice(),
        b"/../../../etc/passwd",
        b"/",
        b"relative/path",
        b"/bad\0path",
    ] {
        let mut buf = Vec::new();
        codec::enc_normalize_lexical_path(&mut buf, path).unwrap();
        let _ = disp
            .dispatch(
                "normalize_lexical_path",
                &buf,
                || policy_kernel::normalize_lexical_path(path),
                codec::dec_lexical_path_result,
            )
            .unwrap();
    }
}

#[test]
fn policy_kernel_classifiers_differential_parity() {
    let disp = active_shadow_dispatcher();
    for name in [
        b"env".as_slice(),
        b"command",
        b"exec",
        b"nohup",
        b"timeout",
        b"nice",
        b"stdbuf",
        b"setsid",
        b"sh",
        b"bash",
        b"dash",
        b"zsh",
        b"python",
        b"python3",
        b"python3.12",
        b"python3.x",
        b"npm",
        b"cargo",
        b"cd",
        b"pushd",
        b"popd",
        b"eval",
        b"builtin",
        b"trap",
        b"source",
        b".",
        b"echo",
    ] {
        let mut buf = Vec::new();
        codec::enc_classify_managed_tool(&mut buf, name).unwrap();
        disp.dispatch(
            "classify_managed_tool",
            &buf,
            || policy_kernel::classify_managed_tool(name),
            codec::dec_managed_tool,
        )
        .unwrap();
    }
    check_wrapper_and_cargo_classifiers(&disp);
}

fn check_wrapper_and_cargo_classifiers(disp: &AuthorityDispatcher) {
    let cases: &[(ManagedTool, &[u8])] = &[
        (ManagedTool::Env, b"-S"),
        (ManagedTool::Env, b"-Sfoo=1"),
        (ManagedTool::Env, b"--split-string=cargo test"),
        (ManagedTool::Env, b"-C"),
        (ManagedTool::Env, b"-C/tmp"),
        (ManagedTool::Env, b"--chdir=/tmp"),
        (ManagedTool::Env, b"-iuFOO"),
        (ManagedTool::Env, b"-iu"),
        (ManagedTool::Env, b"-iC/tmp"),
        (ManagedTool::Env, b"-iC"),
        (ManagedTool::Env, b"-iSfoo"),
        (ManagedTool::Env, b"-iS"),
        (ManagedTool::Env, b"-iz"),
        (ManagedTool::Env, b"-i0v"),
        (ManagedTool::Env, b"FOO=1"),
        (ManagedTool::Env, b"--unknown"),
        (ManagedTool::Shell, b"--norc"),
        (ManagedTool::Shell, b"+e"),
        (ManagedTool::Shell, b"-euc"),
        (ManagedTool::Shell, b"-cs"),
        (ManagedTool::Shell, b"-z"),
        (ManagedTool::Shell, b"-O"),
        (ManagedTool::Shell, b"--bogus"),
        (ManagedTool::Python, b"-uB"),
        (ManagedTool::Python, b"-uBc"),
        (ManagedTool::Python, b"-uBcprint(1)"),
        (ManagedTool::Python, b"-P"),
        (ManagedTool::Python, b"-m"),
        (ManagedTool::Python, b"-mmod"),
        (ManagedTool::Python, b"-Wignore"),
        (ManagedTool::Python, b"-W"),
        (ManagedTool::Python, b"-z"),
        (ManagedTool::Python, b"--unknown"),
        (ManagedTool::Npm, b"--prefix"),
        (ManagedTool::Npm, b"--prefix=."),
        (ManagedTool::Npm, b"-Csub"),
        (ManagedTool::Npm, b"--silent"),
        (ManagedTool::Npm, b"-s"),
        (ManagedTool::Npm, b"--unknown"),
        (ManagedTool::Timeout, b"-sKILL"),
        (ManagedTool::Timeout, b"-k5"),
        (ManagedTool::Timeout, b"-vs"),
        (ManagedTool::Timeout, b"-vz"),
        (ManagedTool::Timeout, b"-v"),
        (ManagedTool::Timeout, b"--signal=KILL"),
        (ManagedTool::Nice, b"-n10"),
        (ManagedTool::Nice, b"-10"),
        (ManagedTool::Nice, b"--adjustment=5"),
        (ManagedTool::Exec, b"-afoo"),
        (ManagedTool::Exec, b"-ca"),
        (ManagedTool::Exec, b"-cz"),
        (ManagedTool::Exec, b"-cl"),
        (ManagedTool::Stdbuf, b"-oL"),
        (ManagedTool::Stdbuf, b"--output=L"),
        (ManagedTool::Setsid, b"-cw"),
        (ManagedTool::Setsid, b"-cz"),
        (ManagedTool::Setsid, b"--wait"),
        (ManagedTool::Command, b"-v"),
        (ManagedTool::Command, b"-p"),
        (ManagedTool::Command, b"-pz"),
        (ManagedTool::Nohup, b"--"),
        (ManagedTool::Nohup, b"-x"),
        (ManagedTool::Cargo, b"x"),
    ];
    for &(tool, arg) in cases {
        let mut buf = Vec::new();
        codec::enc_classify_wrapper_option(&mut buf, tool, arg).unwrap();
        disp.dispatch(
            "classify_wrapper_option",
            &buf,
            || policy_kernel::classify_wrapper_option(tool, arg),
            codec::dec_wrapper_option,
        )
        .unwrap();
    }
    check_cargo_env_npm_classifiers(disp);
}

fn check_cargo_env_npm_classifiers(disp: &AuthorityDispatcher) {
    for arg in [
        b"--config".as_slice(),
        b"--config=alias.x=\"test\"",
        b"--manifest-path",
        b"--manifest-path=/x",
        b"-C",
        b"-C.",
        b"-Z",
        b"-Zunstable-options",
        b"+stable",
        b"-vv",
        b"-qq",
        b"--target-dir",
        b"t",
        b"b",
        b"c",
        b"r",
        b"test",
    ] {
        let mut buf = Vec::new();
        codec::enc_classify_cargo_arg(&mut buf, arg).unwrap();
        disp.dispatch(
            "classify_cargo_arg",
            &buf,
            || policy_kernel::classify_cargo_arg(arg),
            codec::dec_cargo_arg_class,
        )
        .unwrap();
    }
    for assign in [
        b"CARGO_ALIAS_X=test".as_slice(),
        b"BASH_ENV=/tmp/e.sh",
        b"ENV=/tmp/e.sh",
        b"ZDOTDIR=/tmp",
        b"CDPATH=/tmp",
        b"FOO=bar",
        b"not_an_assign",
    ] {
        let mut buf = Vec::new();
        codec::enc_classify_env_assignment(&mut buf, assign).unwrap();
        disp.dispatch(
            "classify_env_assignment",
            &buf,
            || policy_kernel::classify_env_assignment(assign),
            codec::dec_env_assign_class,
        )
        .unwrap();
    }
    for sub in [
        b"test".as_slice(),
        b"t",
        b"tst",
        b"run",
        b"run-script",
        b"rum",
        b"urn",
        b"install",
    ] {
        let mut buf = Vec::new();
        codec::enc_classify_npm_subcommand(&mut buf, sub).unwrap();
        disp.dispatch(
            "classify_npm_subcommand",
            &buf,
            || policy_kernel::classify_npm_subcommand(sub),
            codec::dec_npm_subcommand,
        )
        .unwrap();
    }
}

#[test]
fn policy_kernel_command_verdict_and_session_theorems_differential_parity() {
    let disp = active_shadow_dispatcher();
    check_verdict_theorems(&disp);
    check_session_theorems(&disp);
}

fn check_verdict_theorems(disp: &AuthorityDispatcher) {
    let clean = CommandEvalFacts {
        raw_matches_allow: false,
        raw_matches_skip_source: false,
        normalized_matches_entry: false,
        has_cargo_disqualifying_flag: false,
        has_cargo_alias_env: false,
        is_managed_tool: true,
        has_unknown_flag: false,
        has_dynamic_expansion: false,
        has_multiple_stdin_redirects: false,
        has_non_stdin_fd_decoy: false,
        has_shell_control_bypass: false,
        strict_unresolved: false,
    };
    let cases = [
        CommandEvalFacts {
            raw_matches_allow: true,
            normalized_matches_entry: true,
            has_cargo_disqualifying_flag: true,
            ..clean
        },
        CommandEvalFacts {
            raw_matches_allow: true,
            normalized_matches_entry: true,
            has_cargo_alias_env: true,
            ..clean
        },
        CommandEvalFacts {
            raw_matches_allow: true,
            normalized_matches_entry: true,
            ..clean
        },
        CommandEvalFacts {
            raw_matches_allow: true,
            raw_matches_skip_source: true,
            normalized_matches_entry: true,
            ..clean
        },
        CommandEvalFacts {
            has_unknown_flag: true,
            ..clean
        },
        CommandEvalFacts {
            has_unknown_flag: true,
            strict_unresolved: true,
            ..clean
        },
        CommandEvalFacts {
            has_dynamic_expansion: true,
            strict_unresolved: true,
            ..clean
        },
        CommandEvalFacts {
            has_non_stdin_fd_decoy: true,
            ..clean
        },
        CommandEvalFacts {
            has_shell_control_bypass: true,
            strict_unresolved: true,
            ..clean
        },
        CommandEvalFacts {
            is_managed_tool: false,
            ..clean
        },
    ];
    for facts in cases {
        let mut buf = Vec::new();
        codec::enc_decide_command_verdict(&mut buf, facts);
        let verdict = disp
            .dispatch(
                "decide_command_verdict",
                &buf,
                || policy_kernel::decide_command_verdict(facts),
                codec::dec_command_verdict,
            )
            .unwrap();
        if facts.has_cargo_disqualifying_flag || facts.has_cargo_alias_env {
            assert_ne!(verdict, CommandVerdict::Allow);
            assert_ne!(verdict, CommandVerdict::AllowSkipSource);
        }
    }
}

fn check_session_theorems(disp: &AuthorityDispatcher) {
    let valid_codex = SessionAdmissionFacts {
        host: SessionHost::Codex,
        store_has_codex_bindings: true,
        binding_found: true,
        binding_ended: false,
        directory_matches: true,
        workspace_matches: true,
        cross_tree_or_inherited: false,
        has_agent_id: false,
        has_rules: true,
        has_policy: true,
        has_unsupported_workspace: false,
    };
    let cases = [
        valid_codex,
        SessionAdmissionFacts {
            binding_ended: true,
            ..valid_codex
        },
        SessionAdmissionFacts {
            has_agent_id: true,
            ..valid_codex
        },
        SessionAdmissionFacts {
            directory_matches: false,
            ..valid_codex
        },
        SessionAdmissionFacts {
            binding_found: false,
            cross_tree_or_inherited: true,
            ..valid_codex
        },
        SessionAdmissionFacts {
            binding_found: false,
            cross_tree_or_inherited: false,
            ..valid_codex
        },
        SessionAdmissionFacts {
            has_policy: false,
            ..valid_codex
        },
        SessionAdmissionFacts {
            has_unsupported_workspace: true,
            ..valid_codex
        },
        SessionAdmissionFacts {
            host: SessionHost::OpenCode,
            workspace_matches: false,
            ..valid_codex
        },
        SessionAdmissionFacts {
            host: SessionHost::OpenCode,
            has_rules: false,
            has_policy: false,
            ..valid_codex
        },
    ];
    for facts in cases {
        let mut buf = Vec::new();
        codec::enc_decide_session_admission(&mut buf, facts);
        let adm = disp
            .dispatch(
                "decide_session_admission",
                &buf,
                || policy_kernel::decide_session_admission(facts),
                codec::dec_session_admission,
            )
            .unwrap();
        if facts.binding_ended || facts.has_agent_id || !facts.directory_matches {
            assert_ne!(adm, SessionAdmission::AllowUnrestricted);
            assert_ne!(adm, SessionAdmission::EvaluatePolicy);
        }
    }
}

#[test]
fn journal_repair_all_ops_differential_parity() {
    let disp = active_shadow_dispatcher();
    check_journal_span_and_gap_ops(&disp);
    check_journal_rejection_and_verdict_ops(&disp);
}

fn check_journal_span_and_gap_ops(disp: &AuthorityDispatcher) {
    let samples: &[&[u8]] = &[
        b"",
        b"{\"a\":1}",
        b"corrupt{\"a\":1,\"b\":{\"c\":2}}tail",
        b"{\"received_ms\":1,\"native\":{\"turn_id\":\"{\"received_ms\":2,\"event\":\"Stop\"}tail",
        b"{\"a\":\"hello \\\"world\\\"\"}{\"b\":2}",
        b"{{{{{{{{\"received_ms\":1,\"event\":\"Stop\"}trailing",
    ];
    for &sample in samples {
        let mut buf = Vec::new();
        codec::enc_scan_object_spans(&mut buf, sample).unwrap();
        let spans = disp
            .dispatch(
                "scan_object_spans",
                &buf,
                || journal_repair::scan_object_spans(sample),
                codec::dec_spans,
            )
            .unwrap();
        let mut prev_end = 0usize;
        for &s in &spans {
            assert!(s.start < s.end);
            assert!(s.end <= sample.len());
            assert!(prev_end <= s.start);
            prev_end = s.end;
        }
        let mut gbuf = Vec::new();
        codec::enc_compute_unrecovered_gaps(&mut gbuf, sample.len(), &spans).unwrap();
        let gaps = disp
            .dispatch(
                "compute_unrecovered_gaps",
                &gbuf,
                || journal_repair::compute_unrecovered_gaps(sample.len(), &spans).unwrap(),
                codec::dec_spans,
            )
            .unwrap();
        let covered: usize = spans.iter().chain(&gaps).map(|s| s.end - s.start).sum();
        assert_eq!(covered, sample.len());
    }
}

fn check_journal_rejection_and_verdict_ops(disp: &AuthorityDispatcher) {
    let samples: &[(&[u8], bool)] = &[
        (
            b"{\"received_ms\":1,\"source\":\"session-rejected\",\"event\":\"SessionStart\"}",
            true,
        ),
        (b"{\"received_ms\":1,\"source\":\"session-rejec", true),
        (
            b"{\"received_ms\":{\"received_ms\":1,\"source\":\"session-rejected\"},\"source\":\"agent-report\"}",
            true,
        ),
        (
            b"{\"received_ms\":1,\"source\":\"\\u0073ession-rejected\"}",
            true,
        ),
        (
            b"{\"received_ms\":1,\"source\":\"native-hook\",\"event\":\"SessionStart\",\"native\":{\"source\":\"s",
            false,
        ),
        (
            b"{\"received_ms\":1,\"source\":\"agent-report\",\"summary\":\"{\\\"source\\\":\\\"session-rejected\\\"}\"}",
            false,
        ),
        (b"garbage without braces", false),
    ];
    for &(sample, expected) in samples {
        let mut buf = Vec::new();
        codec::enc_has_rejection_fragment(&mut buf, sample).unwrap();
        let got = disp
            .dispatch(
                "has_rejection_fragment",
                &buf,
                || journal_repair::has_rejection_fragment(sample),
                codec::dec_bool,
            )
            .unwrap();
        assert_eq!(got, expected);
    }
    check_journal_verdict_and_quarantine_theorems(disp);
}

fn check_journal_verdict_and_quarantine_theorems(disp: &AuthorityDispatcher) {
    for hc in [false, true] {
        for hf in [false, true] {
            check_journal_verdict_pair(disp, hc, hf);
        }
    }
    check_journal_quarantine_action(disp);
}

fn check_journal_verdict_pair(disp: &AuthorityDispatcher, hc: bool, hf: bool) {
    for hrec in [false, true] {
        for hrej in [false, true] {
            let facts = RepairDecisionFacts {
                has_corrupt_fragments: hc,
                has_rejection_flag: hf,
                has_recovered_hook_rejection: hrec,
                any_unrecovered_has_rejection_fragment: hrej,
            };
            let mut buf = Vec::new();
            codec::enc_decide_repair_verdict(&mut buf, facts);
            let verdict = disp
                .dispatch(
                    "decide_repair_verdict",
                    &buf,
                    || journal_repair::decide_repair_verdict(facts),
                    codec::dec_repair_verdict,
                )
                .unwrap();
            if !hc {
                assert_eq!(verdict, RepairVerdict::CleanNoOp);
            } else if hrej && !hf && !hrec {
                assert_eq!(verdict, RepairVerdict::BlockedRejectionFragment);
            }
        }
    }
}

fn check_journal_quarantine_action(disp: &AuthorityDispatcher) {
    for existing in [false, true] {
        let mut buf = Vec::new();
        codec::enc_decide_blocked_quarantine_action(&mut buf, existing);
        let action = disp
            .dispatch(
                "decide_blocked_quarantine_action",
                &buf,
                || journal_repair::decide_blocked_quarantine_action(existing),
                codec::dec_blocked_quarantine_action,
            )
            .unwrap();
        let expected = if existing {
            BlockedQuarantineAction::ReuseExisting
        } else {
            BlockedQuarantineAction::WriteOnce
        };
        assert_eq!(action, expected);
    }
    assert!(journal_repair::compute_unrecovered_gaps(5, &[Span { start: 3, end: 2 }]).is_none());
}

#[test]
fn capability_matrix_all_ops_differential_parity() {
    let disp = active_shadow_dispatcher();
    check_caps_compact_and_resend(&disp);
    check_caps_reconcile_and_guard(&disp);
    check_universal_config_and_team(&disp);
}

fn core_matrix() -> CapabilityMatrix {
    CapabilityMatrix {
        session_integrity: SessionIntegrity::PreInvocationAtomic,
        idle_gate: IdleGate::NativeIfIdle,
        tool_policy_host: ToolPolicyHost::FailClosed,
        context_meter: ContextMeter::NativeStepTokens,
        intake_idempotency: IntakeIdempotency::AtMostOnce,
        endpoint_identity: EndpointIdentity::UnixSocketInode,
        has_delivery_hold_window: true,
        supports_native_working_report: true,
        supports_interactive_compact: true,
    }
}

fn tui_matrix() -> CapabilityMatrix {
    CapabilityMatrix {
        session_integrity: SessionIntegrity::PreSubmitCheck,
        idle_gate: IdleGate::HookOnly,
        tool_policy_host: ToolPolicyHost::FailClosed,
        context_meter: ContextMeter::Unknown,
        intake_idempotency: IntakeIdempotency::AtMostOnce,
        endpoint_identity: EndpointIdentity::UnixSocketInode,
        has_delivery_hold_window: false,
        supports_native_working_report: false,
        supports_interactive_compact: true,
    }
}

fn check_caps_compact_and_resend(disp: &AuthorityDispatcher) {
    let core = core_matrix();
    let tui = tui_matrix();
    let no_gate = CapabilityMatrix {
        idle_gate: IdleGate::None,
        ..tui
    };
    let no_compact = CapabilityMatrix {
        supports_interactive_compact: false,
        ..core
    };
    let cases = [
        CapsCompactAdmissionFacts {
            caps: no_compact,
            container_busy: false,
            hook_reports_idle: true,
            native_reported: true,
            native_reports_idle: true,
            native_reports_done: false,
        },
        CapsCompactAdmissionFacts {
            caps: core,
            container_busy: true,
            hook_reports_idle: true,
            native_reported: true,
            native_reports_idle: true,
            native_reports_done: false,
        },
        CapsCompactAdmissionFacts {
            caps: core,
            container_busy: false,
            hook_reports_idle: false,
            native_reported: true,
            native_reports_idle: true,
            native_reports_done: false,
        },
        CapsCompactAdmissionFacts {
            caps: no_gate,
            container_busy: false,
            hook_reports_idle: true,
            native_reported: false,
            native_reports_idle: false,
            native_reports_done: false,
        },
        CapsCompactAdmissionFacts {
            caps: tui,
            container_busy: false,
            hook_reports_idle: true,
            native_reported: false,
            native_reports_idle: false,
            native_reports_done: false,
        },
        CapsCompactAdmissionFacts {
            caps: core,
            container_busy: false,
            hook_reports_idle: true,
            native_reported: true,
            native_reports_idle: true,
            native_reports_done: false,
        },
        CapsCompactAdmissionFacts {
            caps: core,
            container_busy: false,
            hook_reports_idle: true,
            native_reported: true,
            native_reports_idle: false,
            native_reports_done: false,
        },
        CapsCompactAdmissionFacts {
            caps: core,
            container_busy: false,
            hook_reports_idle: true,
            native_reported: true,
            native_reports_idle: false,
            native_reports_done: true,
        },
    ];
    for facts in cases {
        let mut buf = Vec::new();
        codec::enc_decide_compact_admission_by_caps(&mut buf, facts);
        let got = disp
            .dispatch(
                "decide_compact_admission_by_caps",
                &buf,
                || capability_matrix::decide_compact_admission_by_caps(facts),
                codec::dec_caps_compact_admission,
            )
            .unwrap();
        if !facts.caps.supports_interactive_compact {
            assert_eq!(got, CapsCompactAdmission::DenyUnsupported);
        }
    }
    check_caps_resend(disp);
}

fn check_caps_resend(disp: &AuthorityDispatcher) {
    let at_most_once = core_matrix();
    let dedup = CapabilityMatrix {
        intake_idempotency: IntakeIdempotency::ReceiverDedup,
        ..at_most_once
    };
    let cases = [
        ResendAdmissionFacts {
            caps: at_most_once,
            explicit_operator_request: true,
            has_receipt_idempotency_key: true,
            previous_delivery_unconfirmed: true,
        },
        ResendAdmissionFacts {
            caps: dedup,
            explicit_operator_request: false,
            has_receipt_idempotency_key: true,
            previous_delivery_unconfirmed: true,
        },
        ResendAdmissionFacts {
            caps: dedup,
            explicit_operator_request: true,
            has_receipt_idempotency_key: false,
            previous_delivery_unconfirmed: true,
        },
        ResendAdmissionFacts {
            caps: dedup,
            explicit_operator_request: true,
            has_receipt_idempotency_key: true,
            previous_delivery_unconfirmed: false,
        },
        ResendAdmissionFacts {
            caps: dedup,
            explicit_operator_request: true,
            has_receipt_idempotency_key: true,
            previous_delivery_unconfirmed: true,
        },
    ];
    for facts in cases {
        let mut buf = Vec::new();
        codec::enc_decide_resend_admission_by_caps(&mut buf, facts);
        let got = disp
            .dispatch(
                "decide_resend_admission_by_caps",
                &buf,
                || capability_matrix::decide_resend_admission_by_caps(facts),
                codec::dec_resend_admission,
            )
            .unwrap();
        if !facts.explicit_operator_request {
            assert_ne!(got, ResendAdmission::AllowExplicitDedupResend);
        }
    }
}

fn check_caps_reconcile_and_guard(disp: &AuthorityDispatcher) {
    let base = CapsReconcileFacts {
        caps: core_matrix(),
        now_ms: 100_000,
        created_ms: 10_000,
        expires_ms: 200_000,
        required_wait_ms: 65_000,
        native_reports_idle_or_done: true,
        hook_reports_idle: false,
        has_active_invocation: true,
        invocation_received_ms: 20_000,
        latest_stop_non_idle: false,
    };
    let cases = [
        base,
        CapsReconcileFacts {
            expires_ms: 100_000,
            ..base
        },
        CapsReconcileFacts {
            created_ms: 90_000,
            ..base
        },
        CapsReconcileFacts {
            latest_stop_non_idle: true,
            ..base
        },
        CapsReconcileFacts {
            native_reports_idle_or_done: false,
            ..base
        },
        CapsReconcileFacts {
            invocation_received_ms: 99_000,
            ..base
        },
        CapsReconcileFacts {
            caps: tui_matrix(),
            hook_reports_idle: true,
            has_active_invocation: false,
            ..base
        },
        CapsReconcileFacts {
            caps: tui_matrix(),
            hook_reports_idle: true,
            has_active_invocation: true,
            ..base
        },
    ];
    for facts in cases {
        let mut buf = Vec::new();
        codec::enc_decide_reconcile_by_caps(&mut buf, facts);
        disp.dispatch(
            "decide_reconcile_by_caps",
            &buf,
            || capability_matrix::decide_reconcile_by_caps(facts),
            codec::dec_caps_reconcile_verdict,
        )
        .unwrap();
    }
    check_caps_delivery_guard(disp);
}

fn check_caps_delivery_guard(disp: &AuthorityDispatcher) {
    let none = CapabilityMatrix {
        session_integrity: SessionIntegrity::None,
        ..tui_matrix()
    };
    let cases = [
        DeliveryGuardFacts {
            caps: core_matrix(),
            pre_submit_verified: true,
            session_unchanged: true,
            endpoint_verified: true,
        },
        DeliveryGuardFacts {
            caps: tui_matrix(),
            pre_submit_verified: true,
            session_unchanged: true,
            endpoint_verified: true,
        },
        DeliveryGuardFacts {
            caps: none,
            pre_submit_verified: true,
            session_unchanged: true,
            endpoint_verified: true,
        },
        DeliveryGuardFacts {
            caps: core_matrix(),
            pre_submit_verified: true,
            session_unchanged: false,
            endpoint_verified: true,
        },
    ];
    for facts in cases {
        let mut buf = Vec::new();
        codec::enc_decide_delivery_guard_by_caps(&mut buf, facts);
        let got = disp
            .dispatch(
                "decide_delivery_guard_by_caps",
                &buf,
                || capability_matrix::decide_delivery_guard_by_caps(facts),
                codec::dec_delivery_guard_verdict,
            )
            .unwrap();
        if facts.caps.session_integrity == SessionIntegrity::PreSubmitCheck {
            assert_ne!(got, DeliveryGuardVerdict::AtomicPreInvocation);
        }
    }
}

fn check_universal_config_and_team(disp: &AuthorityDispatcher) {
    let cfg_ok = UniversalConfigFacts {
        agent: AgentKind::Codex,
        has_opencode_options: false,
        trust_cwd: false,
        has_explicit_settings_arg: false,
        has_auto_compact_override: false,
        has_host_spec: true,
        host_spec_matches_runtime: true,
    };
    let cfg_cases = [
        cfg_ok,
        UniversalConfigFacts {
            host_spec_matches_runtime: false,
            ..cfg_ok
        },
        UniversalConfigFacts {
            has_opencode_options: true,
            ..cfg_ok
        },
        UniversalConfigFacts {
            agent: AgentKind::Claude,
            trust_cwd: true,
            ..cfg_ok
        },
        UniversalConfigFacts {
            agent: AgentKind::Antigravity,
            trust_cwd: true,
            has_explicit_settings_arg: true,
            ..cfg_ok
        },
        UniversalConfigFacts {
            has_auto_compact_override: true,
            ..cfg_ok
        },
    ];
    for facts in cfg_cases {
        let mut buf = Vec::new();
        codec::enc_validate_universal_config_facts(&mut buf, facts);
        disp.dispatch(
            "validate_universal_config_facts",
            &buf,
            || capability_matrix::validate_universal_config_facts(facts),
            codec::dec_universal_config_error,
        )
        .unwrap();
    }
    let team_ok = UniversalTeamFacts {
        total_role_count: 2,
        distinct_role_count: 2,
        dispatcher_in_roles: true,
        host_spec_matches_runtime: true,
        all_roles_host_placement_match_runtime: true,
    };
    let team_cases = [
        team_ok,
        UniversalTeamFacts {
            host_spec_matches_runtime: false,
            ..team_ok
        },
        UniversalTeamFacts {
            all_roles_host_placement_match_runtime: false,
            ..team_ok
        },
        UniversalTeamFacts {
            distinct_role_count: 1,
            ..team_ok
        },
        UniversalTeamFacts {
            dispatcher_in_roles: false,
            ..team_ok
        },
    ];
    for facts in team_cases {
        let mut buf = Vec::new();
        codec::enc_validate_universal_team_facts(&mut buf, facts);
        disp.dispatch(
            "validate_universal_team_facts",
            &buf,
            || capability_matrix::validate_universal_team_facts(facts),
            codec::dec_universal_team_error,
        )
        .unwrap();
    }
}
