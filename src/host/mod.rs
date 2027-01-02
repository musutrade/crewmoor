//! Static zero-overhead `HostAdapter` boundary consolidating host-specific runtime branches.
//!
//! No dynamic plugin framework: each supported execution host is one variant of [`HostAdapter`],
//! exposing explicit [`CapabilityMatrix`] facts and minimal lifecycle/message primitives.

pub mod herdr_core;
pub mod herdr_tui;
pub mod orca;
pub mod spec;

use crate::{
    Result,
    config::{AgentKind, Config, Runtime},
    decisions::{
        capability_matrix::{
            CapabilityMatrix, CapsCompactAdmission, CapsCompactAdmissionFacts,
            UniversalConfigError, UniversalConfigFacts, UniversalTeamError, UniversalTeamFacts,
        },
        lifecycle::{ConfigCrossFieldError, ConfigFacts, TeamCrossFieldError, TeamFacts},
    },
    feedback::Context,
    message::{self, Binding, Member, Peer, Transport, antigravity::TriggerFailure},
    native::Runner,
    process,
    record::Record,
    team::{Role, Team},
};
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Inputs bundled for [`HostAdapter::bind_member`].
pub struct BindMemberInput<'a> {
    pub context: Context,
    pub session: String,
    pub peer: &'a Peer,
    pub snapshot: &'a Value,
    pub opencode: Option<crate::opencode::binding::Bound>,
}

/// Reconcile wait policy derived from the active host adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostReconcilePolicy {
    pub wait_ms: u64,
}

/// Message endpoint resolved from a team's host configuration.
pub struct HostMessageEndpoint {
    pub socket: PathBuf,
    pub host_spec: Option<spec::HostMessageConfig>,
}

/// Host-specific endpoint guard used by `team compact` and `team rotate`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostEndpointGuard {
    Socket {
        path: PathBuf,
        device: u64,
        inode: u64,
    },
    Orca {
        environment: Option<String>,
        runtime_id: Option<String>,
    },
}

/// Inputs bundled for [`HostAdapter::discover_team`].
pub struct DiscoverInput<'a> {
    pub binary: &'a Path,
    pub client_version: &'a str,
    pub tui_socket: Option<&'a Path>,
    pub tui_workspace_id: Option<String>,
    pub tui_workspace_label: Option<String>,
    pub core_app_target: Option<&'a Path>,
    pub orca_worktree: Option<String>,
    pub orca_environment: Option<String>,
}

/// Static host adapter enum encapsulating Herdr TUI, Herdr Core, and Orca differences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAdapter {
    HerdrTui,
    HerdrCore,
    Orca,
}

impl HostAdapter {
    pub fn for_runtime(runtime: &Runtime) -> Self {
        match runtime {
            Runtime::Tui => Self::HerdrTui,
            Runtime::Core => Self::HerdrCore,
            Runtime::Orca => Self::Orca,
        }
    }

    pub fn capabilities(self, agent: &AgentKind) -> CapabilityMatrix {
        match self {
            Self::HerdrTui => herdr_tui::capabilities(agent),
            Self::HerdrCore => herdr_core::capabilities(agent),
            Self::Orca => orca::capabilities(agent),
        }
    }

    pub fn capabilities_for_record(
        self,
        agent: &AgentKind,
        record: Option<&Record>,
    ) -> CapabilityMatrix {
        match self {
            Self::Orca => orca::capabilities_for_record(agent, record),
            Self::HerdrTui | Self::HerdrCore => self.capabilities(agent),
        }
    }

    pub fn cli_name(self) -> &'static str {
        match self {
            Self::HerdrTui => "herdr",
            Self::HerdrCore => "hc",
            Self::Orca => "orca-ide",
        }
    }

    pub fn is_always_external_host(self) -> bool {
        matches!(self, Self::Orca)
    }

    pub fn supports_tab_rename(self) -> bool {
        matches!(self, Self::HerdrCore)
    }

    pub fn validate_config(self, config: &Config) -> Result<()> {
        validate_config_universal(config)?;
        match self {
            Self::HerdrTui => {
                validate_config_cross_fields(config)?;
                herdr_tui::validate_config(config)
            }
            Self::HerdrCore => {
                validate_config_cross_fields(config)?;
                herdr_core::validate_config(config)
            }
            Self::Orca => orca::validate_config(config),
        }
    }

    pub fn validate_auto_compact_env(self) -> Result<()> {
        match self {
            Self::HerdrTui => Ok(()),
            Self::HerdrCore | Self::Orca => herdr_core::validate_auto_compact_env(),
        }
    }

    pub fn config_extra_argv(self, config: &Config, native_args: &[String]) -> Vec<String> {
        match self {
            Self::HerdrTui => Vec::new(),
            Self::HerdrCore => herdr_core::config_extra_argv(config, native_args),
            Self::Orca => orca::config_extra_argv(config, native_args),
        }
    }

    pub fn validate_team(self, team: &Team) -> Result<()> {
        match self {
            Self::HerdrTui => {
                validate_team_cross_fields(team)?;
                validate_team_universal(team)?;
                herdr_tui::validate_team(team)
            }
            Self::HerdrCore => {
                validate_team_cross_fields(team)?;
                validate_team_universal(team)?;
                herdr_core::validate_team(team)
            }
            Self::Orca => {
                validate_team_universal(team)?;
                orca::validate_team(team)
            }
        }
    }

    pub fn check_team_placement(
        self,
        team: &Team,
        layout: &mut impl FnMut(&crate::app::Binding) -> Result<Value>,
    ) -> Result<()> {
        match self {
            Self::HerdrTui | Self::Orca => Ok(()),
            Self::HerdrCore => herdr_core::check_team_placement(team, layout),
        }
    }

    pub fn role_store_dir(self, team_dir: &Path, role: &str) -> PathBuf {
        match self {
            Self::HerdrTui => team_dir.to_path_buf(),
            Self::HerdrCore | Self::Orca => team_dir.join("roles").join(role),
        }
    }

    pub fn build_role_host_config(
        self,
        team: &Team,
        role: &Role,
        shared: &crate::team::Shared,
    ) -> Result<Option<spec::HostConfig>> {
        match self {
            Self::HerdrTui => Ok(herdr_tui::build_role_host_config(
                team,
                shared.workspace.clone(),
            )),
            Self::HerdrCore => {
                herdr_core::build_role_host_config(team, role, shared.project.clone())
            }
            Self::Orca => orca::build_role_host_config(team, role),
        }
    }

    pub fn shared_placement(self, team: &Team, record: &Record) -> Result<crate::team::Shared> {
        let mut shared = crate::team::Shared::default();
        match self {
            Self::HerdrTui => shared.workspace = herdr_tui::shared_workspace(team, record)?,
            Self::HerdrCore => shared.project = herdr_core::shared_project(team, record)?,
            Self::Orca => {}
        }
        Ok(shared)
    }

    pub fn connect_instance(self, record: &mut Record, runner: &impl Runner) -> Result<()> {
        match self {
            Self::HerdrTui | Self::HerdrCore => connect_socket_instance(record, runner),
            Self::Orca => orca::connect_instance(record, runner),
        }
    }

    pub fn spawn(self, record: &mut Record, runner: &impl Runner) -> Result<()> {
        match self {
            Self::HerdrTui => herdr_tui::spawn(record, runner),
            Self::HerdrCore => herdr_core::spawn(record, runner),
            Self::Orca => orca::spawn(record, runner),
        }
    }

    pub fn inspect(self, record: &mut Record, runner: &impl Runner) -> Result<()> {
        match self {
            Self::HerdrTui => herdr_tui::inspect(record, runner),
            Self::HerdrCore => herdr_core::inspect(record, runner),
            Self::Orca => orca::inspect(record, runner),
        }
    }

    pub fn guard_record(self, record: &Record) -> Result<()> {
        match self {
            Self::HerdrTui => herdr_tui::guard_record(record),
            Self::HerdrCore => herdr_core::guard_record(record),
            Self::Orca => orca::guard_record(record),
        }
    }

    pub fn terminate(self, record: &mut Record, runner: &impl Runner) -> Result<bool> {
        match self {
            Self::HerdrTui => herdr_tui::terminate(record, runner),
            Self::HerdrCore => herdr_core::terminate(record, runner),
            Self::Orca => orca::terminate(record, runner),
        }
    }

    pub fn record_socket(self, record: &Record) -> PathBuf {
        match self {
            Self::HerdrTui => herdr_tui::record_socket(record),
            Self::HerdrCore => herdr_core::record_socket(record),
            Self::Orca => PathBuf::new(),
        }
    }

    pub fn message_endpoint(self, team: &Team) -> Result<HostMessageEndpoint> {
        match self {
            Self::HerdrTui => herdr_tui::message_endpoint(team),
            Self::HerdrCore => herdr_core::message_endpoint(team),
            Self::Orca => orca::message_endpoint(team),
        }
    }

    pub fn peer_launch_argv(self, record: &Record) -> Option<Vec<String>> {
        match self {
            Self::HerdrTui | Self::Orca => None,
            Self::HerdrCore => herdr_core::peer_launch_argv(record),
        }
    }

    pub fn same_launched_resource(self, record: &Record, member: &Member) -> bool {
        match self {
            Self::HerdrTui => herdr_tui::same_launched_resource(record, member),
            Self::HerdrCore => herdr_core::same_launched_resource(record, member),
            Self::Orca => orca::same_launched_resource(record, member),
        }
    }

    pub fn validate_message_config(self, config: &message::Config) -> Result<()> {
        match self {
            Self::HerdrTui => herdr_tui::validate_message_config(config),
            Self::HerdrCore => herdr_core::validate_message_config(config),
            Self::Orca => orca::validate_message_config(config),
        }
    }

    pub fn prepare_binding_endpoint(
        self,
        config: &mut message::Config,
        transport_impl: &impl Transport,
    ) -> Result<spec::HostBindingState> {
        match self {
            Self::HerdrTui | Self::HerdrCore => {
                config.socket = config.socket.canonicalize()?;
                let metadata = fs::metadata(&config.socket)?;
                self.verify_instance(config, transport_impl)?;
                Ok(spec::HostBindingState::for_runtime(
                    &config.runtime,
                    metadata.dev(),
                    metadata.ino(),
                ))
            }
            Self::Orca => orca::prepare_binding_endpoint(config, transport_impl),
        }
    }

    pub fn verify_binding_endpoint(
        self,
        config: &mut message::Config,
        transport_impl: &impl Transport,
    ) -> Result<()> {
        match self {
            Self::HerdrTui | Self::HerdrCore => {
                config.socket = config.socket.canonicalize()?;
                self.verify_instance(config, transport_impl)
            }
            Self::Orca => self.verify_instance(config, transport_impl),
        }
    }

    pub fn verify_instance(
        self,
        config: &message::Config,
        transport_impl: &impl Transport,
    ) -> Result<()> {
        match self {
            Self::HerdrTui => Ok(()),
            Self::HerdrCore => herdr_core::verify_instance(config, transport_impl),
            Self::Orca => orca::verify_instance(config, transport_impl),
        }
    }

    pub fn bind_member(
        self,
        config: &message::Config,
        input: BindMemberInput<'_>,
        transport_impl: &impl Transport,
    ) -> Result<Member> {
        match self {
            Self::HerdrTui => herdr_tui::bind_member(
                config,
                input.context,
                input.session,
                input.peer,
                input.snapshot,
                input.opencode,
                transport_impl,
            ),
            Self::HerdrCore => herdr_core::bind_member(
                input.context,
                input.session,
                input.peer,
                input.snapshot,
                input.opencode,
            ),
            Self::Orca => orca::bind_member(
                input.context,
                input.session,
                input.peer,
                input.snapshot,
                input.opencode,
            ),
        }
    }

    pub fn verify_member_snapshot(self, member: &Member, snapshot: &Value) -> Result<()> {
        match self {
            Self::HerdrTui => herdr_tui::verify_member_snapshot(member, snapshot),
            Self::HerdrCore => herdr_core::verify_member(member, snapshot),
            Self::Orca => orca::verify_member_snapshot(member, snapshot),
        }
    }

    pub fn verify_member(
        self,
        config: &message::Config,
        member: &Member,
        snapshot: &Value,
        transport_impl: &impl Transport,
    ) -> Result<()> {
        match self {
            Self::HerdrTui => herdr_tui::verify_member(config, member, snapshot, transport_impl),
            Self::HerdrCore => herdr_core::verify_member(member, snapshot),
            Self::Orca => orca::verify_member_snapshot(member, snapshot),
        }
    }

    pub fn guard_binding_socket(self, binding: &Binding) -> Result<()> {
        match self {
            Self::HerdrTui | Self::HerdrCore => {
                let metadata = fs::metadata(&binding.config.socket)?;
                if (metadata.dev(), metadata.ino()) != binding.host_binding.socket_id() {
                    return Err("container socket instance changed; refusing message".into());
                }
                Ok(())
            }
            Self::Orca => orca::guard_binding_socket(binding),
        }
    }

    pub fn guard_binding(self, binding: &Binding, transport_impl: &impl Transport) -> Result<()> {
        self.guard_binding_socket(binding)?;
        self.verify_instance(&binding.config, transport_impl)
    }

    pub fn get_member_snapshot(
        self,
        config: &message::Config,
        handle: &str,
        transport_impl: &impl Transport,
    ) -> Result<Value> {
        match self {
            Self::HerdrTui => herdr_tui::get_member_snapshot(config, handle, transport_impl),
            Self::HerdrCore => herdr_core::get_member_snapshot(config, handle, transport_impl),
            Self::Orca => orca::get_member_snapshot(config, handle, transport_impl),
        }
    }

    pub fn prepare_deliver_args(self, recipient: &Member, text: &str) -> Result<Vec<String>> {
        self.check_deliver_size(text)?;
        Ok(self.prompt_args(&recipient.handle, text))
    }

    pub fn deliver(
        self,
        binding: &Binding,
        args: &[String],
        transport_impl: &impl Transport,
    ) -> Result<Value> {
        match self {
            Self::HerdrTui | Self::HerdrCore => transport_impl.call(&binding.config, args),
            Self::Orca => orca::deliver(&binding.config, args, transport_impl),
        }
    }

    fn check_deliver_size(self, text: &str) -> Result<()> {
        #[cfg(target_os = "linux")]
        if matches!(self, Self::HerdrTui | Self::Orca) {
            crate::message::linux_argument_size(text)?;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (self, text);
        Ok(())
    }

    pub fn prompt_args(self, handle: &str, text: &str) -> Vec<String> {
        match self {
            Self::HerdrTui => herdr_tui::prompt_args(handle, text),
            Self::HerdrCore => herdr_core::prompt_args(handle, text),
            Self::Orca => orca::prompt_args(handle, text),
        }
    }

    pub fn verify_prompt_submission(
        self,
        binding: &Binding,
        recipient: &Member,
        value: &Value,
        is_halt: bool,
        transport_impl: &impl Transport,
    ) -> Result<Option<u64>> {
        match self {
            Self::HerdrCore => {
                crate::message::core::submitted(binding, value, is_halt, transport_impl).map(Some)
            }
            Self::HerdrTui => {
                herdr_tui::verify_prompt_acceptance(recipient, value)?;
                crate::message::recheck_bound(binding, is_halt, transport_impl)?;
                Ok(None)
            }
            Self::Orca => {
                orca::verify_prompt_acceptance(&recipient.handle, value)?;
                crate::message::recheck_bound(binding, is_halt, transport_impl)?;
                Ok(None)
            }
        }
    }

    pub fn pre_submit_error_kind(
        self,
        error: &(dyn std::error::Error + 'static),
    ) -> Option<&'static str> {
        match self {
            Self::HerdrTui => None,
            Self::HerdrCore => crate::message::core_pre_submit_kind(error),
            Self::Orca => orca::pre_submit_error_kind(error),
        }
    }

    pub fn verify_bound_prompt_reply(self, reply: &Value) -> Result<()> {
        match self {
            Self::HerdrTui => herdr_tui::verify_bound_prompt_reply(reply),
            Self::HerdrCore => herdr_core::verify_bound_prompt_reply(reply),
            Self::Orca => orca::verify_bound_prompt_reply(reply),
        }
    }

    pub fn deliver_deferred_prompt(
        self,
        record: &Record,
        prompt: &str,
        runner: &impl Runner,
    ) -> Result<()> {
        match self {
            Self::HerdrTui => herdr_tui::deliver_deferred_prompt(record, prompt, runner),
            Self::HerdrCore => herdr_core::deliver_deferred_prompt(record, prompt, runner),
            Self::Orca => orca::deliver_deferred_prompt(record, prompt, runner),
        }
    }

    pub fn is_container_busy(self, snapshot: &Value) -> bool {
        match self {
            Self::HerdrTui => herdr_tui::is_container_busy(snapshot),
            Self::HerdrCore => herdr_core::is_container_busy(snapshot),
            Self::Orca => false,
        }
    }

    pub fn plan_compact(
        self,
        member: &Member,
        snapshot: &Value,
        agent: &AgentKind,
    ) -> Result<Vec<String>> {
        let caps = self.capabilities(agent);
        let facts = CapsCompactAdmissionFacts {
            caps,
            container_busy: self.is_container_busy(snapshot),
            hook_reports_idle: true,
            native_reported: snapshot["reported"] == true,
            native_reports_idle: snapshot["reported"] == true
                && snapshot["status"]["state"].as_str() == Some("idle"),
            native_reports_done: snapshot["reported"] == true
                && snapshot["status"]["state"].as_str() == Some("done"),
        };
        let admission = crate::authority::runtime::decide_compact_admission_by_caps(facts)?;
        self.compact_args(admission, &member.handle)
    }

    pub fn deliver_compact(
        self,
        config: &message::Config,
        args: &[String],
        transport_impl: &impl Transport,
    ) -> Result<Value> {
        match self {
            Self::HerdrTui | Self::HerdrCore => transport_impl.call(config, args),
            Self::Orca => orca::deliver(config, args, transport_impl),
        }
    }

    fn compact_args(self, admission: CapsCompactAdmission, handle: &str) -> Result<Vec<String>> {
        match self {
            Self::HerdrTui => herdr_tui::compact_args(admission, handle),
            Self::HerdrCore => herdr_core::compact_args(admission, handle),
            Self::Orca => orca::compact_args(admission, handle),
        }
    }

    pub fn verify_compact_acceptance(self, member: &Member, value: &Value) -> Result<Option<u64>> {
        match self {
            Self::HerdrTui => herdr_tui::verify_compact_acceptance(member, value),
            Self::HerdrCore => herdr_core::verify_compact_acceptance(value),
            Self::Orca => orca::verify_compact_acceptance(member, value),
        }
    }

    pub fn capture_endpoint_guard(
        self,
        team: &Team,
        record: &Record,
    ) -> Result<(HostMessageEndpoint, HostEndpointGuard)> {
        let ep = self.message_endpoint(team)?;
        match self {
            Self::HerdrTui | Self::HerdrCore => capture_socket_endpoint_guard(ep, record),
            Self::Orca => capture_orca_endpoint_guard(team, record),
        }
    }

    pub fn verify_endpoint_guard(self, guard: &HostEndpointGuard) -> Result<()> {
        match guard {
            HostEndpointGuard::Socket {
                path,
                device,
                inode,
            } => {
                let metadata = fs::metadata(path)?;
                if (metadata.dev(), metadata.ino()) != (*device, *inode) {
                    return Err("container socket instance changed; refusing /compact".into());
                }
                Ok(())
            }
            HostEndpointGuard::Orca { .. } => Ok(()),
        }
    }

    pub fn resolve_team_endpoint(self, team: &Team) -> Result<HostEndpointGuard> {
        match self {
            Self::HerdrTui | Self::HerdrCore => {
                let ep = self.message_endpoint(team)?;
                let path = ep.socket.canonicalize()?;
                let meta = fs::metadata(&path)?;
                Ok(HostEndpointGuard::Socket {
                    path,
                    device: meta.dev(),
                    inode: meta.ino(),
                })
            }
            Self::Orca => orca::resolve_team_endpoint(team),
        }
    }

    pub fn verify_record_endpoint(
        self,
        record: &Record,
        guard: &HostEndpointGuard,
        label: &str,
    ) -> Result<()> {
        match (self, guard) {
            (Self::HerdrTui | Self::HerdrCore, HostEndpointGuard::Socket { path, inode, .. }) => {
                let actual_socket = record.socket().canonicalize()?;
                if actual_socket != *path || record.socket_inode() != Some(*inode) {
                    return Err(format!(
                        "{label} container endpoint/socket changed; refusing rotation"
                    )
                    .into());
                }
                Ok(())
            }
            (Self::Orca, _) => orca::verify_record_endpoint(record, guard, label),
            _ => Err(format!("{label} endpoint guard mismatch").into()),
        }
    }

    pub fn reconcile_policy(self) -> Result<HostReconcilePolicy> {
        match self {
            Self::HerdrTui => Ok(herdr_tui::reconcile_policy()),
            Self::HerdrCore => herdr_core::reconcile_policy(),
            Self::Orca => Ok(orca::reconcile_policy()),
        }
    }

    pub fn require_reconcile_not_working(
        self,
        registry: &Path,
        recipient: &Member,
        session: &str,
        snapshot: &Value,
    ) -> Result<String> {
        match self {
            Self::HerdrTui => {
                herdr_tui::require_reconcile_not_working(registry, recipient, session, snapshot)
            }
            Self::HerdrCore => herdr_core::require_reconcile_not_working(snapshot),
            Self::Orca => orca::require_reconcile_not_working(registry, recipient, session),
        }
    }

    pub fn is_receiver_working(
        self,
        registry: &Path,
        recipient: &Member,
        snapshot: &Value,
    ) -> bool {
        match self {
            Self::HerdrTui => herdr_tui::is_receiver_working(registry, recipient, snapshot),
            Self::HerdrCore => herdr_core::is_receiver_working(snapshot),
            Self::Orca => orca::is_receiver_working(registry, recipient),
        }
    }

    pub(crate) fn trigger_antigravity(
        self,
        binding: &Binding,
        recipient: &Member,
        ticket: &str,
        transport_impl: &impl Transport,
    ) -> std::result::Result<(), TriggerFailure> {
        match self {
            Self::HerdrTui => {
                herdr_tui::trigger_antigravity(binding, recipient, ticket, transport_impl)
            }
            Self::HerdrCore => {
                herdr_core::trigger_antigravity(binding, recipient, ticket, transport_impl)
            }
            Self::Orca => orca::trigger_antigravity(binding, recipient, ticket, transport_impl),
        }
    }

    pub fn native_command(self, record: &Record, cmd: &mut Command) {
        match self {
            Self::HerdrTui => herdr_tui::native_command(record, cmd),
            Self::HerdrCore => herdr_core::native_command(record, cmd),
            Self::Orca => {}
        }
    }

    pub fn native_call_direct(self, record: &Record, args: &[String]) -> Option<Result<Value>> {
        match self {
            Self::Orca => Some(orca::native_call(record, args)),
            Self::HerdrTui | Self::HerdrCore => None,
        }
    }

    pub fn boot_native(self, record: &Record) -> Result<process::Identity> {
        match self {
            Self::HerdrTui => herdr_tui::boot_native(record),
            Self::HerdrCore => herdr_core::boot_native(record),
            Self::Orca => Err("Orca runtime does not boot a private local server".into()),
        }
    }

    pub fn unwrap_payload(self, value: Value) -> Result<Value> {
        match self {
            Self::HerdrTui => herdr_tui::unwrap_payload(value),
            Self::HerdrCore => Ok(value),
            Self::Orca => orca::unwrap_payload(value),
        }
    }

    pub fn allows_empty_success(self, args: &[String]) -> bool {
        match self {
            Self::HerdrTui => crate::native::empty_success(args),
            Self::HerdrCore | Self::Orca => false,
        }
    }

    pub fn transport_call_limit(self, args: &[String]) -> Result<Duration> {
        match self {
            Self::HerdrTui => Ok(herdr_tui::transport_call_limit()),
            Self::HerdrCore => herdr_core::transport_call_limit(args),
            Self::Orca => Ok(orca::transport_call_limit(args)),
        }
    }

    pub fn transport_call_within(
        self,
        config: &message::Config,
        args: &[String],
        limit: Duration,
    ) -> Result<Value> {
        match self {
            Self::HerdrTui => herdr_tui::transport_call_within(config, args, limit),
            Self::HerdrCore => herdr_core::transport_call_within(config, args, limit),
            Self::Orca => orca::transport_call_within(config, args, limit),
        }
    }

    pub fn discover_team(
        self,
        input: DiscoverInput<'_>,
    ) -> Result<(spec::HostTeamConfig, String, Option<Value>)> {
        match self {
            Self::HerdrTui => discover_tui_team(input),
            Self::HerdrCore => discover_core_team(input),
            Self::Orca => discover_orca_team(input),
        }
    }
}

fn capture_socket_endpoint_guard(
    ep: HostMessageEndpoint,
    record: &Record,
) -> Result<(HostMessageEndpoint, HostEndpointGuard)> {
    let socket = ep.socket.canonicalize()?;
    if socket != record.socket().canonicalize()? {
        return Err("team endpoint socket differs from launched record; refusing /compact".into());
    }
    let metadata = fs::metadata(&socket)?;
    if Some(metadata.ino()) != record.socket_inode() {
        return Err("container socket instance changed; refusing /compact".into());
    }
    let guard = HostEndpointGuard::Socket {
        path: socket.clone(),
        device: metadata.dev(),
        inode: metadata.ino(),
    };
    Ok((
        HostMessageEndpoint {
            socket,
            host_spec: ep.host_spec,
        },
        guard,
    ))
}

fn capture_orca_endpoint_guard(
    team: &Team,
    record: &Record,
) -> Result<(HostMessageEndpoint, HostEndpointGuard)> {
    let guard = orca::capture_endpoint_guard(team, record)?;
    let HostEndpointGuard::Orca {
        environment,
        runtime_id,
    } = &guard
    else {
        return Err("unexpected Orca endpoint guard".into());
    };
    Ok((
        HostMessageEndpoint {
            socket: PathBuf::new(),
            host_spec: Some(spec::HostMessageConfig::Orca {
                environment: environment.clone(),
                runtime_id: runtime_id.clone(),
            }),
        },
        guard,
    ))
}

fn connect_socket_instance(record: &mut Record, runner: &impl Runner) -> Result<()> {
    set_connect_phase(record, true)?;
    if record.config.tui_host().is_none() {
        record.server = Some(runner.boot(record)?);
        record.save()?;
    }
    if record.server_owned {
        crate::native::wait_socket(&record.socket())?;
    }
    record.capture_socket()?;
    set_connect_phase(record, false)
}

fn set_connect_phase(record: &mut Record, intent: bool) -> Result<()> {
    record.phase = match (record.server_owned, intent) {
        (true, true) => crate::record::Phase::ServerRequestIntent,
        (false, true) => crate::record::Phase::HostConnectIntent,
        (true, false) => crate::record::Phase::ServerStarted,
        (false, false) => crate::record::Phase::HostConnected,
    };
    record.save()
}

fn discover_tui_team(
    input: DiscoverInput<'_>,
) -> Result<(spec::HostTeamConfig, String, Option<Value>)> {
    let (Some(socket), None) = (input.tui_socket, input.core_app_target) else {
        return Err("template needs tui + host.socket, or core + existing app_target".into());
    };
    let (spec, server_version) = herdr_tui::discover_team(
        input.binary,
        socket,
        input.tui_workspace_id,
        input.tui_workspace_label,
    )?;
    Ok((spec, server_version, None))
}

fn discover_core_team(
    input: DiscoverInput<'_>,
) -> Result<(spec::HostTeamConfig, String, Option<Value>)> {
    let (None, Some(target)) = (input.tui_socket, input.core_app_target) else {
        return Err("template needs tui + host.socket, or core + existing app_target".into());
    };
    let (spec, server_version, layout) = herdr_core::discover_team(target, input.client_version)?;
    Ok((spec, server_version, Some(layout)))
}

fn discover_orca_team(
    input: DiscoverInput<'_>,
) -> Result<(spec::HostTeamConfig, String, Option<Value>)> {
    if input.tui_socket.is_some() || input.core_app_target.is_some() {
        return Err("runtime=orca template must not configure Herdr host or app_target".into());
    }
    let (spec, server_version) =
        orca::discover_team(input.binary, input.orca_worktree, input.orca_environment)?;
    Ok((spec, server_version, None))
}

fn validate_config_universal(config: &Config) -> Result<()> {
    let facts = UniversalConfigFacts {
        agent: config.agent.as_decision(),
        has_opencode_options: config.opencode.is_some(),
        trust_cwd: config.trust_cwd,
        has_explicit_settings_arg: config.agent_args.iter().any(|a| a == "--settings"),
        has_auto_compact_override: config.auto_compact_override.is_some(),
        has_host_spec: config.host_spec.is_some(),
        host_spec_matches_runtime: config
            .host_spec
            .as_ref()
            .is_none_or(|s| s.matches_runtime(&config.runtime)),
    };
    let verdict = crate::authority::runtime::validate_universal_config_facts(facts)?;
    universal_config_result(config, verdict)
}

const UNIVERSAL_CONFIG_MESSAGES: &[&str] = &[
    "",
    "host_spec does not match configured runtime",
    "opencode options require agent=opencode",
    "trust_cwd is supported for antigravity and codex only",
    "trust_cwd conflicts with explicit Antigravity --settings",
    "auto_compact_override is supported for antigravity only",
];

fn universal_config_result(config: &Config, err: UniversalConfigError) -> Result<()> {
    if err == UniversalConfigError::Ok {
        return Ok(());
    }
    if err == UniversalConfigError::HostSpecRuntimeMismatch {
        return Err(host_spec_mismatch_message(config).into());
    }
    Err(UNIVERSAL_CONFIG_MESSAGES[err as usize].into())
}

fn host_spec_mismatch_message(config: &Config) -> &'static str {
    tui_mismatch_message(config)
        .or_else(|| core_mismatch_message(config))
        .unwrap_or("host_spec does not match configured runtime")
}

fn tui_mismatch_message(config: &Config) -> Option<&'static str> {
    if config.tui_host().is_some() {
        return Some("external host mode requires tui");
    }
    if config.tui_workspace_label().is_some() || config.tui_team_workspace().is_some() {
        return Some("workspace labels and team workspace require tui");
    }
    None
}

fn core_mismatch_message(config: &Config) -> Option<&'static str> {
    if config.core_app().is_some() {
        return Some("app binding requires core runtime");
    }
    if config.core_team_project().is_some() {
        return Some("team project requires core project placement");
    }
    None
}

const CONFIG_CROSS_FIELD_MESSAGES: &[&str] = &[
    "",
    "choose app or app_target, not both",
    "external host mode requires tui",
    "app binding requires core runtime",
    "host and app cannot both be configured",
    "workspace labels and team workspace require tui",
    "team workspace needs a host without workspace_id",
    "team project requires core project placement",
    "opencode options require agent=opencode",
    "core feedback marker needs an existing App/core target",
    "trust_cwd is supported for antigravity and codex only",
    "trust_cwd conflicts with explicit Antigravity --settings",
    "auto_compact_override is supported for antigravity only",
    "core team name collides with reserved role artifact filename",
];

fn validate_config_cross_fields(config: &Config) -> Result<()> {
    let Some(runtime) = config.runtime.as_decision() else {
        return Ok(());
    };
    let reserved = crate::authority::runtime::is_reserved_core_team_name(config.team.as_bytes())?;
    let facts = ConfigFacts {
        runtime,
        agent: config.agent.as_decision(),
        has_app: config.core_app().is_some(),
        has_app_target: config.core_app_target().is_some(),
        has_host: config.tui_host().is_some(),
        host_has_workspace_id: config.tui_host().is_some_and(|h| h.workspace_id.is_some()),
        has_workspace_label: config.tui_workspace_label().is_some(),
        has_team_workspace: config.tui_team_workspace().is_some(),
        has_team_project: config.core_team_project().is_some(),
        app_has_space_id: config.core_app().is_some_and(|a| a.space_id.is_some()),
        has_opencode_options: config.opencode.is_some(),
        has_feedback_instance: config.feedback_instance.is_some(),
        trust_cwd: config.trust_cwd,
        has_explicit_settings_arg: config.agent_args.iter().any(|a| a == "--settings"),
        has_auto_compact_override: config.auto_compact_override.is_some(),
        team_name_reserved_for_core: reserved,
    };
    let verdict = crate::authority::runtime::validate_config_cross_fields(facts)?;
    if verdict == ConfigCrossFieldError::Ok {
        return Ok(());
    }
    Err(CONFIG_CROSS_FIELD_MESSAGES[verdict as usize].into())
}

const TEAM_CROSS_FIELD_MESSAGES: &[&str] = &[
    "",
    "runtime=tui team needs host and no app_target",
    "runtime=core team needs app_target and no host",
    "team needs at least two distinct roles",
    "dispatcher role is not in this team",
    "role tab_id needs runtime=core",
    "workspace_label needs runtime=tui",
    "core team name collides with reserved role artifact filename",
];

fn validate_team_cross_fields(team: &Team) -> Result<()> {
    let Some(runtime) = team.runtime.as_decision() else {
        return Ok(());
    };
    let reserved = crate::authority::runtime::is_reserved_core_team_name(team.team.as_bytes())?;
    let distinct = distinct_role_count(&team.roles);
    let facts = TeamFacts {
        runtime,
        has_host: team.tui_host().is_some(),
        has_app_target: team.core_app_target().is_some(),
        total_role_count: team.roles.len() as u64,
        distinct_role_count: distinct,
        dispatcher_in_roles: team.roles.iter().any(|r| r.role == team.dispatcher),
        any_role_has_tab_id: team.roles.iter().any(|r| r.core_tab_id().is_some()),
        has_workspace_label: team.tui_workspace_label().is_some(),
        team_name_reserved_for_core: reserved,
    };
    let verdict = crate::authority::runtime::validate_team_cross_fields(facts)?;
    team_cross_field_result(team, verdict)
}

fn team_cross_field_result(team: &Team, err: TeamCrossFieldError) -> Result<()> {
    if err == TeamCrossFieldError::Ok {
        return Ok(());
    }
    if err == TeamCrossFieldError::RoleTabIdRequiresCore
        && let Some(role) = team.roles.iter().find(|r| r.core_tab_id().is_some())
    {
        return Err(format!("role {} tab_id needs runtime=core", role.role).into());
    }
    Err(TEAM_CROSS_FIELD_MESSAGES[err as usize].into())
}

fn validate_team_universal(team: &Team) -> Result<()> {
    let distinct = distinct_role_count(&team.roles);
    let facts = UniversalTeamFacts {
        total_role_count: team.roles.len() as u64,
        distinct_role_count: distinct,
        dispatcher_in_roles: team.roles.iter().any(|r| r.role == team.dispatcher),
        host_spec_matches_runtime: team
            .host_spec
            .as_ref()
            .is_some_and(|s| s.matches_runtime(&team.runtime)),
        all_roles_host_placement_match_runtime: team.roles.iter().all(|r| {
            r.host_placement
                .as_ref()
                .is_none_or(|p| p.matches_runtime(&team.runtime))
        }),
    };
    let verdict = crate::authority::runtime::validate_universal_team_facts(facts)?;
    universal_team_result(verdict)
}

const UNIVERSAL_TEAM_MESSAGES: &[&str] = &[
    "",
    "team host_spec does not match configured runtime",
    "role host_placement does not match configured runtime",
    "team needs at least two distinct roles",
    "dispatcher role is not in this team",
];

fn universal_team_result(err: UniversalTeamError) -> Result<()> {
    if err == UniversalTeamError::Ok {
        return Ok(());
    }
    Err(UNIVERSAL_TEAM_MESSAGES[err as usize].into())
}

fn distinct_role_count(roles: &[Role]) -> u64 {
    let mut names: Vec<_> = roles.iter().map(|r| r.role.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    names.len() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn universal_result_and_mismatch_helpers_cover_all_error_variants() {
        let base = Config {
            schema_version: Some(crate::config::CURRENT_SCHEMA_VERSION),
            team: "alpha".into(),
            role: "dev".into(),
            runtime: Runtime::Core,
            cwd: PathBuf::from("/tmp"),
            store: PathBuf::from("/tmp/store"),
            endpoint_dir: None,
            runtime_binary: PathBuf::from("/bin/true"),
            runtime_version: "hc 0.1.23".into(),
            agent: AgentKind::Codex,
            agent_executable: PathBuf::from("/bin/true"),
            agent_version: None,
            agent_args: Vec::new(),
            feedback_instance: None,
            initial_prompt: None,
            opencode: None,
            feedback_registry: None,
            tool_guard: None,
            label: None,
            trust_cwd: false,
            defer_initial_prompt: false,
            auto_compact_override: None,
            host_spec: None,
        };
        assert_eq!(
            host_spec_mismatch_message(&base),
            "host_spec does not match configured runtime"
        );
        let mut ws = base.clone();
        ws.host_spec = Some(spec::HostConfig::HerdrTui {
            host: None,
            workspace_label: Some("w".into()),
            team_workspace: None,
        });
        assert_eq!(
            host_spec_mismatch_message(&ws),
            "workspace labels and team workspace require tui"
        );
        let mut proj = base.clone();
        proj.runtime = Runtime::Tui;
        proj.host_spec = Some(spec::HostConfig::HerdrCore {
            app: None,
            app_target: None,
            team_project: Some(crate::project::Project {
                id: "p1".into(),
                cwd: PathBuf::from("/tmp"),
                core_id: "c1".into(),
                space_id: "sp1".into(),
                tab_id: "tb1".into(),
            }),
        });
        assert_eq!(
            host_spec_mismatch_message(&proj),
            "team project requires core project placement"
        );
        assert!(universal_team_result(UniversalTeamError::Ok).is_ok());
        assert!(universal_team_result(UniversalTeamError::HostSpecRuntimeMismatch).is_err());
        assert!(universal_config_result(&base, UniversalConfigError::Ok).is_ok());
        assert!(
            universal_config_result(&base, UniversalConfigError::AutoCompactRequiresAntigravity)
                .is_err()
        );
    }
}
