//! Pure capability-matrix decision kernel (`CMRA` v4, opcodes `0x60..=0x65`).
//!
//! Mirrored 1:1 by `rattle-authority/capability_matrix` (`#![total]` + AnTT proofs).
//! Zero I/O, `#[repr(u8)]` enums, low cyclomatic complexity (`CRAP <= 10`).

use crate::decisions::lifecycle::AgentKind;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum SessionIntegrity {
    None = 0,
    PreSubmitCheck = 1,
    PreInvocationAtomic = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum IdleGate {
    None = 0,
    HookOnly = 1,
    NativeIfIdle = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ToolPolicyHost {
    None = 0,
    FailOpen = 1,
    FailClosed = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ContextMeter {
    Unknown = 0,
    NativeStepTokens = 1,
    NativeWindow = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum IntakeIdempotency {
    AtMostOnce = 0,
    ReceiverDedup = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum EndpointIdentity {
    UnixSocketInode = 0,
    RuntimeHandle = 1,
    RemoteEndpoint = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityMatrix {
    pub session_integrity: SessionIntegrity,
    pub idle_gate: IdleGate,
    pub tool_policy_host: ToolPolicyHost,
    pub context_meter: ContextMeter,
    pub intake_idempotency: IntakeIdempotency,
    pub endpoint_identity: EndpointIdentity,
    pub has_delivery_hold_window: bool,
    pub supports_native_working_report: bool,
    pub supports_interactive_compact: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CapsCompactAdmission {
    DenyUnsupported = 0,
    DenyContainerBusy = 1,
    DenyHookNotIdle = 2,
    DenyNoIdleGate = 3,
    DenyNativeNotIdle = 4,
    AllowHookVerified = 5,
    AllowNativeIfIdle = 6,
}

const ALL_CAPS_COMPACT_ADMISSIONS: &[CapsCompactAdmission] = &[
    CapsCompactAdmission::DenyUnsupported,
    CapsCompactAdmission::DenyContainerBusy,
    CapsCompactAdmission::DenyHookNotIdle,
    CapsCompactAdmission::DenyNoIdleGate,
    CapsCompactAdmission::DenyNativeNotIdle,
    CapsCompactAdmission::AllowHookVerified,
    CapsCompactAdmission::AllowNativeIfIdle,
];

impl CapsCompactAdmission {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_CAPS_COMPACT_ADMISSIONS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapsCompactAdmissionFacts {
    pub caps: CapabilityMatrix,
    pub container_busy: bool,
    pub hook_reports_idle: bool,
    pub native_reported: bool,
    pub native_reports_idle: bool,
    pub native_reports_done: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ResendAdmission {
    DenyAtMostOnce = 0,
    DenyAutoRetryForbidden = 1,
    DenyMissingIdempotencyKey = 2,
    DenyNotUnconfirmed = 3,
    AllowExplicitDedupResend = 4,
}

const ALL_RESEND_ADMISSIONS: &[ResendAdmission] = &[
    ResendAdmission::DenyAtMostOnce,
    ResendAdmission::DenyAutoRetryForbidden,
    ResendAdmission::DenyMissingIdempotencyKey,
    ResendAdmission::DenyNotUnconfirmed,
    ResendAdmission::AllowExplicitDedupResend,
];

impl ResendAdmission {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_RESEND_ADMISSIONS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResendAdmissionFacts {
    pub caps: CapabilityMatrix,
    pub explicit_operator_request: bool,
    pub has_receipt_idempotency_key: bool,
    pub previous_delivery_unconfirmed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CapsReconcileVerdict {
    AllowExpired = 0,
    DenyWaitWindowNotElapsed = 1,
    DenyNotIdleOrActiveInvocation = 2,
    AllowNativeIdle = 3,
    AllowHookIdle = 4,
}

const ALL_CAPS_RECONCILE_VERDICTS: &[CapsReconcileVerdict] = &[
    CapsReconcileVerdict::AllowExpired,
    CapsReconcileVerdict::DenyWaitWindowNotElapsed,
    CapsReconcileVerdict::DenyNotIdleOrActiveInvocation,
    CapsReconcileVerdict::AllowNativeIdle,
    CapsReconcileVerdict::AllowHookIdle,
];

impl CapsReconcileVerdict {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_CAPS_RECONCILE_VERDICTS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapsReconcileFacts {
    pub caps: CapabilityMatrix,
    pub now_ms: u64,
    pub created_ms: u64,
    pub expires_ms: u64,
    pub required_wait_ms: u64,
    pub native_reports_idle_or_done: bool,
    pub hook_reports_idle: bool,
    pub has_active_invocation: bool,
    pub invocation_received_ms: u64,
    pub latest_stop_non_idle: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DeliveryGuardVerdict {
    UnverifiedRefused = 0,
    NonAtomicPreSubmit = 1,
    AtomicPreInvocation = 2,
}

const ALL_DELIVERY_GUARD_VERDICTS: &[DeliveryGuardVerdict] = &[
    DeliveryGuardVerdict::UnverifiedRefused,
    DeliveryGuardVerdict::NonAtomicPreSubmit,
    DeliveryGuardVerdict::AtomicPreInvocation,
];

impl DeliveryGuardVerdict {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_DELIVERY_GUARD_VERDICTS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeliveryGuardFacts {
    pub caps: CapabilityMatrix,
    pub pre_submit_verified: bool,
    pub session_unchanged: bool,
    pub endpoint_verified: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum UniversalConfigError {
    Ok = 0,
    HostSpecRuntimeMismatch = 1,
    OpenCodeOptionsRequireOpenCode = 2,
    TrustCwdUnsupportedAgent = 3,
    TrustCwdConflictsWithSettings = 4,
    AutoCompactRequiresAntigravity = 5,
}

const ALL_UNIVERSAL_CONFIG_ERRORS: &[UniversalConfigError] = &[
    UniversalConfigError::Ok,
    UniversalConfigError::HostSpecRuntimeMismatch,
    UniversalConfigError::OpenCodeOptionsRequireOpenCode,
    UniversalConfigError::TrustCwdUnsupportedAgent,
    UniversalConfigError::TrustCwdConflictsWithSettings,
    UniversalConfigError::AutoCompactRequiresAntigravity,
];

impl UniversalConfigError {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_UNIVERSAL_CONFIG_ERRORS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UniversalConfigFacts {
    pub agent: AgentKind,
    pub has_opencode_options: bool,
    pub trust_cwd: bool,
    pub has_explicit_settings_arg: bool,
    pub has_auto_compact_override: bool,
    pub has_host_spec: bool,
    pub host_spec_matches_runtime: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum UniversalTeamError {
    Ok = 0,
    HostSpecRuntimeMismatch = 1,
    RoleHostPlacementMismatch = 2,
    NeedTwoDistinctRoles = 3,
    DispatcherNotInRoles = 4,
}

const ALL_UNIVERSAL_TEAM_ERRORS: &[UniversalTeamError] = &[
    UniversalTeamError::Ok,
    UniversalTeamError::HostSpecRuntimeMismatch,
    UniversalTeamError::RoleHostPlacementMismatch,
    UniversalTeamError::NeedTwoDistinctRoles,
    UniversalTeamError::DispatcherNotInRoles,
];

impl UniversalTeamError {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_UNIVERSAL_TEAM_ERRORS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UniversalTeamFacts {
    pub total_role_count: u64,
    pub distinct_role_count: u64,
    pub dispatcher_in_roles: bool,
    pub host_spec_matches_runtime: bool,
    pub all_roles_host_placement_match_runtime: bool,
}

/// Opcode `0x60`: Decide `/compact` admission solely from [`CapabilityMatrix`] and observed facts.
pub fn decide_compact_admission_by_caps(f: CapsCompactAdmissionFacts) -> CapsCompactAdmission {
    if !f.caps.supports_interactive_compact {
        return CapsCompactAdmission::DenyUnsupported;
    }
    if f.container_busy {
        return CapsCompactAdmission::DenyContainerBusy;
    }
    if !f.hook_reports_idle {
        return CapsCompactAdmission::DenyHookNotIdle;
    }
    decide_compact_idle_gate(f)
}

fn decide_compact_idle_gate(f: CapsCompactAdmissionFacts) -> CapsCompactAdmission {
    match f.caps.idle_gate {
        IdleGate::None => CapsCompactAdmission::DenyNoIdleGate,
        IdleGate::HookOnly => CapsCompactAdmission::AllowHookVerified,
        IdleGate::NativeIfIdle => decide_native_idle_compact(f),
    }
}

fn decide_native_idle_compact(f: CapsCompactAdmissionFacts) -> CapsCompactAdmission {
    if f.native_reports_idle {
        CapsCompactAdmission::AllowNativeIfIdle
    } else if f.native_reported && !f.native_reports_done {
        CapsCompactAdmission::DenyNativeNotIdle
    } else {
        CapsCompactAdmission::AllowHookVerified
    }
}

/// Opcode `0x61`: Decide explicit resend admission; auto-retry and at-most-once are always denied.
pub fn decide_resend_admission_by_caps(f: ResendAdmissionFacts) -> ResendAdmission {
    if f.caps.intake_idempotency != IntakeIdempotency::ReceiverDedup {
        return ResendAdmission::DenyAtMostOnce;
    }
    if !f.explicit_operator_request {
        return ResendAdmission::DenyAutoRetryForbidden;
    }
    if !f.has_receipt_idempotency_key {
        return ResendAdmission::DenyMissingIdempotencyKey;
    }
    if !f.previous_delivery_unconfirmed {
        return ResendAdmission::DenyNotUnconfirmed;
    }
    ResendAdmission::AllowExplicitDedupResend
}

fn elapsed_at_least(now: u64, start: u64, required: u64) -> bool {
    now >= start && (now - start) >= required
}

/// Opcode `0x62`: Decide orphan ticket reconciliation solely from [`CapabilityMatrix`] and timings.
pub fn decide_reconcile_by_caps(f: CapsReconcileFacts) -> CapsReconcileVerdict {
    if f.now_ms >= f.expires_ms {
        return CapsReconcileVerdict::AllowExpired;
    }
    if !elapsed_at_least(f.now_ms, f.created_ms, f.required_wait_ms) {
        return CapsReconcileVerdict::DenyWaitWindowNotElapsed;
    }
    if f.latest_stop_non_idle {
        return CapsReconcileVerdict::DenyNotIdleOrActiveInvocation;
    }
    decide_live_reconcile_by_caps(f)
}

fn decide_live_reconcile_by_caps(f: CapsReconcileFacts) -> CapsReconcileVerdict {
    if f.caps.supports_native_working_report {
        return decide_native_reconcile_by_caps(f);
    }
    if f.hook_reports_idle && !f.has_active_invocation {
        CapsReconcileVerdict::AllowHookIdle
    } else {
        CapsReconcileVerdict::DenyNotIdleOrActiveInvocation
    }
}

fn decide_native_reconcile_by_caps(f: CapsReconcileFacts) -> CapsReconcileVerdict {
    if !f.native_reports_idle_or_done {
        return CapsReconcileVerdict::DenyNotIdleOrActiveInvocation;
    }
    let cleared_by_hold = f.caps.has_delivery_hold_window
        && elapsed_at_least(f.now_ms, f.invocation_received_ms, f.required_wait_ms);
    if !f.has_active_invocation || cleared_by_hold {
        CapsReconcileVerdict::AllowNativeIdle
    } else {
        CapsReconcileVerdict::DenyNotIdleOrActiveInvocation
    }
}

/// Opcode `0x63`: Honestly classify delivery guard strength without promoting pre-submit checks.
pub fn decide_delivery_guard_by_caps(f: DeliveryGuardFacts) -> DeliveryGuardVerdict {
    if !f.endpoint_verified || !f.session_unchanged || !f.pre_submit_verified {
        return DeliveryGuardVerdict::UnverifiedRefused;
    }
    match f.caps.session_integrity {
        SessionIntegrity::None => DeliveryGuardVerdict::UnverifiedRefused,
        SessionIntegrity::PreSubmitCheck => DeliveryGuardVerdict::NonAtomicPreSubmit,
        SessionIntegrity::PreInvocationAtomic => DeliveryGuardVerdict::AtomicPreInvocation,
    }
}

/// Opcode `0x64`: Validate host-independent configuration facts.
pub fn validate_universal_config_facts(f: UniversalConfigFacts) -> UniversalConfigError {
    if f.has_host_spec && !f.host_spec_matches_runtime {
        return UniversalConfigError::HostSpecRuntimeMismatch;
    }
    if f.has_opencode_options && f.agent != AgentKind::OpenCode {
        return UniversalConfigError::OpenCodeOptionsRequireOpenCode;
    }
    validate_universal_agent_flags(f)
}

fn validate_universal_agent_flags(f: UniversalConfigFacts) -> UniversalConfigError {
    let trust_ok = matches!(f.agent, AgentKind::Codex | AgentKind::Antigravity);
    if f.trust_cwd && !trust_ok {
        return UniversalConfigError::TrustCwdUnsupportedAgent;
    }
    if f.trust_cwd && f.agent == AgentKind::Antigravity && f.has_explicit_settings_arg {
        return UniversalConfigError::TrustCwdConflictsWithSettings;
    }
    if f.has_auto_compact_override && f.agent != AgentKind::Antigravity {
        return UniversalConfigError::AutoCompactRequiresAntigravity;
    }
    UniversalConfigError::Ok
}

/// Opcode `0x65`: Validate host-independent team facts.
pub fn validate_universal_team_facts(f: UniversalTeamFacts) -> UniversalTeamError {
    if !f.host_spec_matches_runtime {
        return UniversalTeamError::HostSpecRuntimeMismatch;
    }
    if !f.all_roles_host_placement_match_runtime {
        return UniversalTeamError::RoleHostPlacementMismatch;
    }
    if f.distinct_role_count != f.total_role_count || f.distinct_role_count < 2 {
        return UniversalTeamError::NeedTwoDistinctRoles;
    }
    if !f.dispatcher_in_roles {
        return UniversalTeamError::DispatcherNotInRoles;
    }
    UniversalTeamError::Ok
}
