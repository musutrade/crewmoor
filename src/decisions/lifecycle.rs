//! Pure lifecycle, resource ownership, team stop planning, config/team cross-field
//! validation, binding consistency, and compact admission/error-classification decisions.
//!
//! Mirrored 1:1 by `rattle-authority/lifecycle` (`#![total]` + AnTT proofs).

/// Canonical lifecycle phase discriminant matching `crate::record::Phase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Prepared = 0,
    ServerRequestIntent = 1,
    HostConnectIntent = 2,
    ServerStarted = 3,
    HostConnected = 4,
    WorkspaceCreated = 5,
    TabCreated = 6,
    AgentRequestIntent = 7,
    Observed = 8,
    StopIntent = 9,
    TargetRemoved = 10,
    TargetStoppedHostRetained = 11,
    PartialStop = 12,
    Stopped = 13,
    UnknownOutcome = 14,
}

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

impl Phase {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_PHASES.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RuntimeKind {
    Tui = 0,
    Core = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AgentKind {
    Codex = 0,
    Claude = 1,
    OpenCode = 2,
    Antigravity = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StopPath {
    AlreadyStopped = 0,
    StopUnstarted = 1,
    GuardAndStop = 2,
}

const ALL_STOP_PATHS: &[StopPath] = &[
    StopPath::AlreadyStopped,
    StopPath::StopUnstarted,
    StopPath::GuardAndStop,
];

impl StopPath {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_STOP_PATHS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OperateCommand {
    Inspect = 0,
    Stop = 1,
    Invalid = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OperateAction {
    RejectWithoutMutation = 0,
    NoopAlreadyStopped = 1,
    ExecuteInspect = 2,
    ExecuteStop = 3,
}

const ALL_OPERATE_ACTIONS: &[OperateAction] = &[
    OperateAction::RejectWithoutMutation,
    OperateAction::NoopAlreadyStopped,
    OperateAction::ExecuteInspect,
    OperateAction::ExecuteStop,
];

impl OperateAction {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_OPERATE_ACTIONS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StopFinishAction {
    TargetStoppedAndRelease = 0,
    PartialStopRetainBinding = 1,
    ConfirmExitAndStop = 2,
}

const ALL_STOP_FINISH_ACTIONS: &[StopFinishAction] = &[
    StopFinishAction::TargetStoppedAndRelease,
    StopFinishAction::PartialStopRetainBinding,
    StopFinishAction::ConfirmExitAndStop,
];

impl StopFinishAction {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_STOP_FINISH_ACTIONS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TabRenameDecision {
    NotAdopted = 0,
    SharedTabSkipped = 1,
    SharedRoleConflict = 2,
    Unchanged = 3,
    Rename = 4,
}

const ALL_TAB_RENAME_DECISIONS: &[TabRenameDecision] = &[
    TabRenameDecision::NotAdopted,
    TabRenameDecision::SharedTabSkipped,
    TabRenameDecision::SharedRoleConflict,
    TabRenameDecision::Unchanged,
    TabRenameDecision::Rename,
];

impl TabRenameDecision {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_TAB_RENAME_DECISIONS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PostStopCleanupAction {
    NoCleanup = 0,
    RevokeAntigravity = 1,
    EndCodexStore = 2,
    EndOpenCodeSession = 3,
}

const ALL_CLEANUP_ACTIONS: &[PostStopCleanupAction] = &[
    PostStopCleanupAction::NoCleanup,
    PostStopCleanupAction::RevokeAntigravity,
    PostStopCleanupAction::EndCodexStore,
    PostStopCleanupAction::EndOpenCodeSession,
];

impl PostStopCleanupAction {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_CLEANUP_ACTIONS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ConfigCrossFieldError {
    Ok = 0,
    AppAndAppTargetConflict = 1,
    HostRequiresTui = 2,
    AppRequiresCore = 3,
    HostAndAppConflict = 4,
    TuiPlacementRequiresTui = 5,
    TeamWorkspaceNeedsHostWithoutWorkspace = 6,
    TeamProjectNeedsCoreProjectPlacement = 7,
    OpenCodeOptionsRequireOpenCode = 8,
    CoreFeedbackNeedsApp = 9,
    TrustCwdUnsupportedAgent = 10,
    TrustCwdConflictsWithSettings = 11,
    AutoCompactRequiresAntigravity = 12,
    ReservedCoreTeamName = 13,
}

const ALL_CONFIG_ERRORS: &[ConfigCrossFieldError] = &[
    ConfigCrossFieldError::Ok,
    ConfigCrossFieldError::AppAndAppTargetConflict,
    ConfigCrossFieldError::HostRequiresTui,
    ConfigCrossFieldError::AppRequiresCore,
    ConfigCrossFieldError::HostAndAppConflict,
    ConfigCrossFieldError::TuiPlacementRequiresTui,
    ConfigCrossFieldError::TeamWorkspaceNeedsHostWithoutWorkspace,
    ConfigCrossFieldError::TeamProjectNeedsCoreProjectPlacement,
    ConfigCrossFieldError::OpenCodeOptionsRequireOpenCode,
    ConfigCrossFieldError::CoreFeedbackNeedsApp,
    ConfigCrossFieldError::TrustCwdUnsupportedAgent,
    ConfigCrossFieldError::TrustCwdConflictsWithSettings,
    ConfigCrossFieldError::AutoCompactRequiresAntigravity,
    ConfigCrossFieldError::ReservedCoreTeamName,
];

impl ConfigCrossFieldError {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_CONFIG_ERRORS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigFacts {
    pub runtime: RuntimeKind,
    pub agent: AgentKind,
    pub has_app: bool,
    pub has_app_target: bool,
    pub has_host: bool,
    pub host_has_workspace_id: bool,
    pub has_workspace_label: bool,
    pub has_team_workspace: bool,
    pub has_team_project: bool,
    pub app_has_space_id: bool,
    pub has_opencode_options: bool,
    pub has_feedback_instance: bool,
    pub trust_cwd: bool,
    pub has_explicit_settings_arg: bool,
    pub has_auto_compact_override: bool,
    pub team_name_reserved_for_core: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TeamCrossFieldError {
    Ok = 0,
    TuiNeedsHostOnly = 1,
    CoreNeedsAppTargetOnly = 2,
    NeedTwoDistinctRoles = 3,
    DispatcherNotInRoles = 4,
    RoleTabIdRequiresCore = 5,
    WorkspaceLabelRequiresTui = 6,
    ReservedCoreTeamName = 7,
}

const ALL_TEAM_ERRORS: &[TeamCrossFieldError] = &[
    TeamCrossFieldError::Ok,
    TeamCrossFieldError::TuiNeedsHostOnly,
    TeamCrossFieldError::CoreNeedsAppTargetOnly,
    TeamCrossFieldError::NeedTwoDistinctRoles,
    TeamCrossFieldError::DispatcherNotInRoles,
    TeamCrossFieldError::RoleTabIdRequiresCore,
    TeamCrossFieldError::WorkspaceLabelRequiresTui,
    TeamCrossFieldError::ReservedCoreTeamName,
];

impl TeamCrossFieldError {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_TEAM_ERRORS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TeamFacts {
    pub runtime: RuntimeKind,
    pub has_host: bool,
    pub has_app_target: bool,
    pub total_role_count: u64,
    pub distinct_role_count: u64,
    pub dispatcher_in_roles: bool,
    pub any_role_has_tab_id: bool,
    pub has_workspace_label: bool,
    pub team_name_reserved_for_core: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FilePresence {
    Missing = 0,
    Present = 1,
    Unreadable = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BindingVerdict {
    NotApplicable = 0,
    Unreadable = 1,
    Unbound = 2,
    Partial = 3,
    Conflict = 4,
    Consistent = 5,
}

const ALL_BINDING_VERDICTS: &[BindingVerdict] = &[
    BindingVerdict::NotApplicable,
    BindingVerdict::Unreadable,
    BindingVerdict::Unbound,
    BindingVerdict::Partial,
    BindingVerdict::Conflict,
    BindingVerdict::Consistent,
];

impl BindingVerdict {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_BINDING_VERDICTS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BindingFacts {
    pub is_dispatcher: bool,
    pub binding_file: FilePresence,
    pub binding_ref: FilePresence,
    pub ref_target_matches: bool,
    pub team_matches: bool,
    pub config_peers_match: bool,
    pub dispatcher_context_ok: bool,
    pub dispatcher_has_handle: bool,
    pub dispatcher_handle_matches: bool,
    pub dispatcher_session_ok: bool,
    pub dispatcher_opencode_ok: bool,
    pub worker_context_ok: bool,
    pub worker_has_handle: bool,
    pub worker_handle_matches: bool,
    pub worker_session_ok: bool,
    pub worker_opencode_ok: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CompactAdmission {
    DenyUnsupportedAgent = 0,
    DenyContainerBusy = 1,
    DenyHookNotIdle = 2,
    DenyCoreNotIdle = 3,
    AllowTuiPrompt = 4,
    AllowCoreSendIfIdle = 5,
    AllowCoreSendHookVerified = 6,
}

const ALL_COMPACT_ADMISSIONS: &[CompactAdmission] = &[
    CompactAdmission::DenyUnsupportedAgent,
    CompactAdmission::DenyContainerBusy,
    CompactAdmission::DenyHookNotIdle,
    CompactAdmission::DenyCoreNotIdle,
    CompactAdmission::AllowTuiPrompt,
    CompactAdmission::AllowCoreSendIfIdle,
    CompactAdmission::AllowCoreSendHookVerified,
];

impl CompactAdmission {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_COMPACT_ADMISSIONS.get(usize::from(tag)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactAdmissionFacts {
    pub runtime: RuntimeKind,
    pub agent: AgentKind,
    pub container_busy: bool,
    pub hook_reports_idle: bool,
    pub core_reported: bool,
    pub core_reports_idle: bool,
    pub core_reports_done: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CompactErrorKind {
    NotStarted = 0,
    StateMismatch = 1,
    Blocked = 2,
    TerminalNotFound = 3,
    SpawnError = 4,
    CoreTimeoutConfigError = 5,
    PostWriteError = 6,
    OtherTransportError = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CompactFailureClass {
    PreWriteRefused = 0,
    Unconfirmed = 1,
}

const ALL_COMPACT_FAILURE_CLASSES: &[CompactFailureClass] = &[
    CompactFailureClass::PreWriteRefused,
    CompactFailureClass::Unconfirmed,
];

impl CompactFailureClass {
    pub fn from_tag(tag: u8) -> Option<Self> {
        ALL_COMPACT_FAILURE_CLASSES.get(usize::from(tag)).copied()
    }
}

const RESERVED_CORE_TEAM_NAMES: &[&[u8]] = &[
    b"context",
    b"binding",
    b"tool-policy",
    b"launch",
    b"rotations",
    b"record",
    b"team",
];

pub fn phase_is_stopped(phase: Phase) -> bool {
    matches!(phase, Phase::Stopped | Phase::TargetStoppedHostRetained)
}

pub fn phase_is_uncertain(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::UnknownOutcome | Phase::PartialStop | Phase::StopIntent | Phase::TargetRemoved
    )
}

pub fn can_stop_unstarted(
    phase: Phase,
    request_issued: bool,
    has_server: bool,
    has_handle: bool,
) -> bool {
    phase == Phase::Prepared && !request_issued && !has_server && !has_handle
}

pub fn decide_stop_path(
    phase: Phase,
    request_issued: bool,
    has_server: bool,
    has_handle: bool,
) -> StopPath {
    if phase_is_stopped(phase) {
        StopPath::AlreadyStopped
    } else if can_stop_unstarted(phase, request_issued, has_server, has_handle) {
        StopPath::StopUnstarted
    } else {
        StopPath::GuardAndStop
    }
}

pub fn decide_operate_action(cmd: OperateCommand, phase: Phase) -> OperateAction {
    match cmd {
        OperateCommand::Invalid => OperateAction::RejectWithoutMutation,
        OperateCommand::Inspect => operate_inspect_action(phase),
        OperateCommand::Stop => operate_stop_action(phase),
    }
}

fn operate_inspect_action(phase: Phase) -> OperateAction {
    if phase_is_stopped(phase) {
        OperateAction::RejectWithoutMutation
    } else {
        OperateAction::ExecuteInspect
    }
}

fn operate_stop_action(phase: Phase) -> OperateAction {
    if phase_is_stopped(phase) {
        OperateAction::NoopAlreadyStopped
    } else {
        OperateAction::ExecuteStop
    }
}

pub fn should_preserve_unknown_outcome(
    cmd: OperateCommand,
    phase_before: Phase,
    mutated: bool,
) -> bool {
    cmd != OperateCommand::Invalid && !phase_is_stopped(phase_before) && mutated
}

pub fn finish_stop_action(server_owned: bool, empty: bool) -> StopFinishAction {
    if !server_owned {
        StopFinishAction::TargetStoppedAndRelease
    } else if empty {
        StopFinishAction::ConfirmExitAndStop
    } else {
        StopFinishAction::PartialStopRetainBinding
    }
}

pub fn decide_tui_workspace_owned(
    has_external_host_workspace: bool,
    has_team_workspace: bool,
    actual_matches_team_workspace: bool,
) -> bool {
    if has_external_host_workspace {
        false
    } else if has_team_workspace {
        actual_matches_team_workspace
    } else {
        true
    }
}

pub fn tab_owned_by_team(
    has_root: bool,
    has_target_terminal: bool,
    total_terminals: u64,
    owned_terminals: u64,
    non_terminal_or_unknown_nodes: u64,
) -> bool {
    has_root
        && has_target_terminal
        && total_terminals > 0
        && owned_terminals == total_terminals
        && non_terminal_or_unknown_nodes == 0
}

pub fn decide_tab_rename(
    tab_found: bool,
    tab_owned: bool,
    shared_by_multiple_roles: bool,
    name_matches_target: bool,
) -> TabRenameDecision {
    if !tab_found {
        return TabRenameDecision::NotAdopted;
    }
    if !tab_owned {
        return TabRenameDecision::SharedTabSkipped;
    }
    decide_owned_tab_rename(shared_by_multiple_roles, name_matches_target)
}

fn decide_owned_tab_rename(
    shared_by_multiple_roles: bool,
    name_matches_target: bool,
) -> TabRenameDecision {
    if shared_by_multiple_roles {
        TabRenameDecision::SharedRoleConflict
    } else if name_matches_target {
        TabRenameDecision::Unchanged
    } else {
        TabRenameDecision::Rename
    }
}

pub fn stop_order_priority(is_dispatcher: bool) -> u8 {
    u8::from(is_dispatcher)
}

pub fn plan_role_stop_cleanup(
    stop_succeeded: bool,
    has_record: bool,
    phase_after_stop: Phase,
    has_context: bool,
    agent: AgentKind,
) -> PostStopCleanupAction {
    if !cleanup_allowed(stop_succeeded, has_record, phase_after_stop, has_context) {
        return PostStopCleanupAction::NoCleanup;
    }
    agent_cleanup_action(agent)
}

fn cleanup_allowed(
    stop_succeeded: bool,
    has_record: bool,
    phase_after_stop: Phase,
    has_context: bool,
) -> bool {
    stop_succeeded && has_context && (!has_record || phase_is_stopped(phase_after_stop))
}

fn agent_cleanup_action(agent: AgentKind) -> PostStopCleanupAction {
    match agent {
        AgentKind::Codex => PostStopCleanupAction::EndCodexStore,
        AgentKind::Claude => PostStopCleanupAction::NoCleanup,
        AgentKind::OpenCode => PostStopCleanupAction::EndOpenCodeSession,
        AgentKind::Antigravity => PostStopCleanupAction::RevokeAntigravity,
    }
}

pub fn is_reserved_core_team_name(name: &[u8]) -> bool {
    RESERVED_CORE_TEAM_NAMES.contains(&name)
}

pub fn validate_config_cross_fields(f: ConfigFacts) -> ConfigCrossFieldError {
    if let Some(err) = check_config_runtime_endpoints(f) {
        return err;
    }
    if let Some(err) = check_config_placements(f) {
        return err;
    }
    check_config_agent_rules(f).unwrap_or(ConfigCrossFieldError::Ok)
}

fn check_config_runtime_endpoints(f: ConfigFacts) -> Option<ConfigCrossFieldError> {
    if f.runtime == RuntimeKind::Core && f.team_name_reserved_for_core {
        return Some(ConfigCrossFieldError::ReservedCoreTeamName);
    }
    if f.has_app && f.has_app_target {
        return Some(ConfigCrossFieldError::AppAndAppTargetConflict);
    }
    check_config_host_app_runtime(f)
}

fn check_config_host_app_runtime(f: ConfigFacts) -> Option<ConfigCrossFieldError> {
    if f.has_host && f.has_app {
        return Some(ConfigCrossFieldError::HostAndAppConflict);
    }
    if f.has_host && f.runtime != RuntimeKind::Tui {
        return Some(ConfigCrossFieldError::HostRequiresTui);
    }
    if f.has_app && f.runtime != RuntimeKind::Core {
        return Some(ConfigCrossFieldError::AppRequiresCore);
    }
    None
}

fn check_config_placements(f: ConfigFacts) -> Option<ConfigCrossFieldError> {
    let has_tui_place = f.has_workspace_label || f.has_team_workspace;
    if has_tui_place && f.runtime != RuntimeKind::Tui {
        return Some(ConfigCrossFieldError::TuiPlacementRequiresTui);
    }
    if f.has_team_workspace && (!f.has_host || f.host_has_workspace_id) {
        return Some(ConfigCrossFieldError::TeamWorkspaceNeedsHostWithoutWorkspace);
    }
    check_config_team_project(f)
}

fn check_config_team_project(f: ConfigFacts) -> Option<ConfigCrossFieldError> {
    let bad_core_place =
        f.runtime != RuntimeKind::Core || (!f.has_app && !f.has_app_target) || f.app_has_space_id;
    if f.has_team_project && bad_core_place {
        return Some(ConfigCrossFieldError::TeamProjectNeedsCoreProjectPlacement);
    }
    None
}

fn check_config_agent_rules(f: ConfigFacts) -> Option<ConfigCrossFieldError> {
    if f.has_opencode_options && f.agent != AgentKind::OpenCode {
        return Some(ConfigCrossFieldError::OpenCodeOptionsRequireOpenCode);
    }
    let bad_core_fb = f.has_feedback_instance
        && f.runtime == RuntimeKind::Core
        && !f.has_app
        && f.agent != AgentKind::OpenCode;
    if bad_core_fb {
        return Some(ConfigCrossFieldError::CoreFeedbackNeedsApp);
    }
    check_config_trust_and_compact(f)
}

fn check_config_trust_and_compact(f: ConfigFacts) -> Option<ConfigCrossFieldError> {
    let trust_supported = matches!(f.agent, AgentKind::Codex | AgentKind::Antigravity);
    if f.trust_cwd && !trust_supported {
        return Some(ConfigCrossFieldError::TrustCwdUnsupportedAgent);
    }
    if f.trust_cwd && f.agent == AgentKind::Antigravity && f.has_explicit_settings_arg {
        return Some(ConfigCrossFieldError::TrustCwdConflictsWithSettings);
    }
    if f.has_auto_compact_override && f.agent != AgentKind::Antigravity {
        return Some(ConfigCrossFieldError::AutoCompactRequiresAntigravity);
    }
    None
}

pub fn validate_team_cross_fields(f: TeamFacts) -> TeamCrossFieldError {
    if let Some(err) = check_team_runtime_target(f) {
        return err;
    }
    check_team_roles_and_labels(f).unwrap_or(TeamCrossFieldError::Ok)
}

fn check_team_runtime_target(f: TeamFacts) -> Option<TeamCrossFieldError> {
    if f.runtime == RuntimeKind::Core && f.team_name_reserved_for_core {
        return Some(TeamCrossFieldError::ReservedCoreTeamName);
    }
    if f.runtime == RuntimeKind::Tui && (!f.has_host || f.has_app_target) {
        return Some(TeamCrossFieldError::TuiNeedsHostOnly);
    }
    if f.runtime == RuntimeKind::Core && (f.has_host || !f.has_app_target) {
        return Some(TeamCrossFieldError::CoreNeedsAppTargetOnly);
    }
    None
}

fn check_team_roles_and_labels(f: TeamFacts) -> Option<TeamCrossFieldError> {
    if f.distinct_role_count != f.total_role_count || f.distinct_role_count < 2 {
        return Some(TeamCrossFieldError::NeedTwoDistinctRoles);
    }
    if !f.dispatcher_in_roles {
        return Some(TeamCrossFieldError::DispatcherNotInRoles);
    }
    check_team_optional_fields(f)
}

fn check_team_optional_fields(f: TeamFacts) -> Option<TeamCrossFieldError> {
    if f.runtime != RuntimeKind::Core && f.any_role_has_tab_id {
        return Some(TeamCrossFieldError::RoleTabIdRequiresCore);
    }
    if f.runtime != RuntimeKind::Tui && f.has_workspace_label {
        return Some(TeamCrossFieldError::WorkspaceLabelRequiresTui);
    }
    None
}

pub fn decide_binding_status(f: BindingFacts) -> BindingVerdict {
    if f.is_dispatcher {
        return BindingVerdict::NotApplicable;
    }
    if f.binding_file == FilePresence::Unreadable || f.binding_ref == FilePresence::Unreadable {
        return BindingVerdict::Unreadable;
    }
    classify_readable_binding(f)
}

fn classify_readable_binding(f: BindingFacts) -> BindingVerdict {
    let has_file = f.binding_file == FilePresence::Present;
    let has_ref = f.binding_ref == FilePresence::Present;
    if !has_file && !has_ref {
        return BindingVerdict::Unbound;
    }
    if !has_file || !has_ref {
        return BindingVerdict::Partial;
    }
    if binding_members_consistent(f) {
        BindingVerdict::Consistent
    } else {
        BindingVerdict::Conflict
    }
}

fn binding_members_consistent(f: BindingFacts) -> bool {
    let common_ok = f.ref_target_matches && f.team_matches && f.config_peers_match;
    common_ok && binding_dispatcher_ok(f) && binding_worker_ok(f)
}

fn binding_dispatcher_ok(f: BindingFacts) -> bool {
    f.dispatcher_context_ok
        && f.dispatcher_has_handle
        && f.dispatcher_handle_matches
        && f.dispatcher_session_ok
        && f.dispatcher_opencode_ok
}

fn binding_worker_ok(f: BindingFacts) -> bool {
    f.worker_context_ok
        && f.worker_has_handle
        && f.worker_handle_matches
        && f.worker_session_ok
        && f.worker_opencode_ok
}

pub fn decide_compact_admission(f: CompactAdmissionFacts) -> CompactAdmission {
    if f.agent == AgentKind::OpenCode {
        return CompactAdmission::DenyUnsupportedAgent;
    }
    if f.container_busy {
        return CompactAdmission::DenyContainerBusy;
    }
    if !f.hook_reports_idle {
        return CompactAdmission::DenyHookNotIdle;
    }
    decide_compact_runtime_admission(f)
}

fn decide_compact_runtime_admission(f: CompactAdmissionFacts) -> CompactAdmission {
    if f.runtime == RuntimeKind::Tui {
        return CompactAdmission::AllowTuiPrompt;
    }
    if f.core_reports_idle {
        CompactAdmission::AllowCoreSendIfIdle
    } else if f.core_reported && !f.core_reports_done {
        CompactAdmission::DenyCoreNotIdle
    } else {
        CompactAdmission::AllowCoreSendHookVerified
    }
}

const COMPACT_FAILURE_TABLE: &[CompactFailureClass] = &[
    CompactFailureClass::PreWriteRefused, // NotStarted
    CompactFailureClass::PreWriteRefused, // StateMismatch
    CompactFailureClass::PreWriteRefused, // Blocked
    CompactFailureClass::PreWriteRefused, // TerminalNotFound
    CompactFailureClass::PreWriteRefused, // SpawnError
    CompactFailureClass::PreWriteRefused, // CoreTimeoutConfigError
    CompactFailureClass::Unconfirmed,     // PostWriteError
    CompactFailureClass::Unconfirmed,     // OtherTransportError
];

pub fn classify_compact_failure(kind: CompactErrorKind) -> CompactFailureClass {
    COMPACT_FAILURE_TABLE[kind as usize]
}
