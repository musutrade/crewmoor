use super::Transport;
use crate::{
    Result,
    config::{
        CURRENT_SCHEMA_VERSION, Runtime, deserialize_versioned, serialize_schema_version,
        validate_schema_version,
    },
    feedback::model::{self, Context},
    host::{
        HostAdapter,
        spec::{HostBindingState, HostMemberState, HostMessageConfig},
    },
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    pub instance: String,
    pub handle: String,
    pub agent_executable: Option<PathBuf>,
    /// Launch-time facts from the team record; absent in configurations before #78.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<Launch>,
}
/// What the team launched: the executable image and, for core terminals, the exact argv.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<crate::process::Executable>,
    /// Native Agent executable image when distinct from `image` (OpenCode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_image: Option<crate::process::Executable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
}
impl Peer {
    pub(super) fn image(&self) -> Option<&crate::process::Executable> {
        self.launch.as_ref()?.image.as_ref()
    }
    pub(crate) fn native_image(&self) -> Option<&crate::process::Executable> {
        self.launch.as_ref()?.native_image.as_ref()
    }
    pub(super) fn argv(&self) -> Option<&[String]> {
        self.launch.as_ref()?.argv.as_deref()
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub runtime: Runtime,
    pub runtime_binary: PathBuf,
    pub socket: PathBuf,
    pub feedback_registry: PathBuf,
    /// Explicit running TEAM_DIR/team.json; missing in pre-#71 bindings.
    pub team_config: Option<PathBuf>,
    /// Legacy data only: retained when migrating, never used to compose a message.
    pub worker_constraint: Option<String>,
    /// Nested host-specific message channel config (Schema v2).
    pub host_spec: Option<HostMessageConfig>,
    pub dispatcher: Peer,
    pub worker: Peer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigV1 {
    #[serde(default = "default_runtime")]
    runtime: Runtime,
    #[serde(default)]
    core_id: Option<String>,
    #[serde(default)]
    core_version: Option<String>,
    runtime_binary: PathBuf,
    socket: PathBuf,
    feedback_registry: PathBuf,
    #[serde(default)]
    team_config: Option<PathBuf>,
    #[serde(default)]
    worker_constraint: Option<String>,
    dispatcher: Peer,
    worker: Peer,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfigV2 {
    #[serde(default = "default_runtime")]
    runtime: Runtime,
    runtime_binary: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    socket: Option<PathBuf>,
    feedback_registry: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team_config: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker_constraint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_spec: Option<HostMessageConfig>,
    dispatcher: Peer,
    worker: Peer,
}

fn msg_config_from_v1(v1: ConfigV1) -> std::result::Result<Config, String> {
    let host_spec = match v1.runtime {
        Runtime::Core => Some(HostMessageConfig::HerdrCore {
            core_id: v1.core_id,
            core_version: v1.core_version,
        }),
        Runtime::Tui if v1.core_id.is_some() || v1.core_version.is_some() => {
            Some(HostMessageConfig::HerdrCore {
                core_id: v1.core_id,
                core_version: v1.core_version,
            })
        }
        Runtime::Tui => Some(HostMessageConfig::HerdrTui {}),
        Runtime::Orca => {
            return Err("runtime=orca message config requires schema_version = 2".into());
        }
    };
    Ok(Config {
        runtime: v1.runtime,
        runtime_binary: v1.runtime_binary,
        socket: v1.socket,
        feedback_registry: v1.feedback_registry,
        team_config: v1.team_config,
        worker_constraint: v1.worker_constraint,
        host_spec,
        dispatcher: v1.dispatcher,
        worker: v1.worker,
    })
}

fn msg_config_from_v2(v2: ConfigV2) -> std::result::Result<Config, String> {
    let socket = resolve_v2_socket(&v2.runtime, v2.socket)?;
    Ok(Config {
        runtime: v2.runtime,
        runtime_binary: v2.runtime_binary,
        socket,
        feedback_registry: v2.feedback_registry,
        team_config: v2.team_config,
        worker_constraint: v2.worker_constraint,
        host_spec: v2.host_spec,
        dispatcher: v2.dispatcher,
        worker: v2.worker,
    })
}

fn resolve_v2_socket(
    runtime: &Runtime,
    socket: Option<PathBuf>,
) -> std::result::Result<PathBuf, String> {
    if *runtime == Runtime::Orca {
        return resolve_orca_v2_socket(socket);
    }
    socket.ok_or_else(|| "missing field `socket` in message config".into())
}

fn resolve_orca_v2_socket(socket: Option<PathBuf>) -> std::result::Result<PathBuf, String> {
    match socket {
        None => Ok(PathBuf::new()),
        Some(path) if path.as_os_str().is_empty() => Ok(PathBuf::new()),
        Some(_) => Err("runtime=orca message config must not specify socket".into()),
    }
}

fn wire_socket(socket: &Path) -> Option<PathBuf> {
    (!socket.as_os_str().is_empty()).then(|| socket.to_path_buf())
}

impl Serialize for Config {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let wire = ConfigV2 {
            runtime: self.runtime.clone(),
            runtime_binary: self.runtime_binary.clone(),
            socket: wire_socket(&self.socket),
            feedback_registry: self.feedback_registry.clone(),
            team_config: self.team_config.clone(),
            worker_constraint: self.worker_constraint.clone(),
            host_spec: self.host_spec.clone(),
            dispatcher: self.dispatcher.clone(),
            worker: self.worker.clone(),
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Config {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let is_v2 = raw.as_object().is_some_and(|map| {
            map.contains_key("host_spec")
                || map.get("runtime").and_then(serde_json::Value::as_str) == Some("orca")
        });
        if is_v2 {
            let v2: ConfigV2 = serde_json::from_value(raw).map_err(serde::de::Error::custom)?;
            msg_config_from_v2(v2).map_err(serde::de::Error::custom)
        } else {
            let v1: ConfigV1 = serde_json::from_value(raw).map_err(serde::de::Error::custom)?;
            msg_config_from_v1(v1).map_err(serde::de::Error::custom)
        }
    }
}

#[derive(Debug)]
pub struct Member {
    pub context: Context,
    pub handle: String,
    /// Hook-registered session at bind time; absent in bindings saved before #15.
    pub native_session: Option<String>,
    pub opencode: Option<crate::opencode::binding::Bound>,
    /// Nested host-specific bound member identity (Schema v2).
    pub host_member: HostMemberState,
}

impl Member {
    pub fn tui_terminal_id(&self) -> Option<&str> {
        match &self.host_member {
            HostMemberState::HerdrTui { terminal_id, .. } => terminal_id.as_deref(),
            HostMemberState::HerdrCore { .. } | HostMemberState::Orca { .. } => None,
        }
    }

    pub fn tui_workspace_id(&self) -> Option<&str> {
        match &self.host_member {
            HostMemberState::HerdrTui { workspace_id, .. } => workspace_id.as_deref(),
            HostMemberState::HerdrCore { .. } | HostMemberState::Orca { .. } => None,
        }
    }

    pub fn tui_process(&self) -> Option<&crate::process::Identity> {
        match &self.host_member {
            HostMemberState::HerdrTui { process, .. } => process.as_ref(),
            HostMemberState::HerdrCore { .. } | HostMemberState::Orca { .. } => None,
        }
    }

    pub fn core_identity(&self) -> Option<&super::core::Identity> {
        match &self.host_member {
            HostMemberState::HerdrCore { core } => core.as_ref(),
            HostMemberState::HerdrTui { .. } | HostMemberState::Orca { .. } => None,
        }
    }

    pub fn orca_incarnation_id(&self) -> Option<&str> {
        match &self.host_member {
            HostMemberState::Orca { incarnation_id, .. } => incarnation_id.as_deref(),
            HostMemberState::HerdrTui { .. } | HostMemberState::HerdrCore { .. } => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberV1 {
    context: Context,
    handle: String,
    #[serde(default)]
    terminal_id: Option<String>,
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    core: Option<super::core::Identity>,
    #[serde(default)]
    native_session: Option<String>,
    #[serde(default)]
    process: Option<crate::process::Identity>,
    #[serde(default)]
    opencode: Option<crate::opencode::binding::Bound>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MemberV2 {
    context: Context,
    handle: String,
    #[serde(default)]
    native_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opencode: Option<crate::opencode::binding::Bound>,
    host_member: HostMemberState,
}

fn member_from_v1(v1: MemberV1, runtime: &Runtime) -> std::result::Result<Member, String> {
    let host_member = match runtime {
        Runtime::Tui => HostMemberState::HerdrTui {
            terminal_id: v1.terminal_id,
            workspace_id: v1.workspace_id,
            process: v1.process,
        },
        Runtime::Core => HostMemberState::HerdrCore { core: v1.core },
        Runtime::Orca => return Err("runtime=orca member requires schema_version = 2".into()),
    };
    Ok(Member {
        context: v1.context,
        handle: v1.handle,
        native_session: v1.native_session,
        opencode: v1.opencode,
        host_member,
    })
}

fn member_from_v2(v2: MemberV2) -> Member {
    Member {
        context: v2.context,
        handle: v2.handle,
        native_session: v2.native_session,
        opencode: v2.opencode,
        host_member: v2.host_member,
    }
}

fn member_to_v2(member: &Member) -> MemberV2 {
    MemberV2 {
        context: member.context.clone(),
        handle: member.handle.clone(),
        native_session: member.native_session.clone(),
        opencode: member.opencode.clone(),
        host_member: member.host_member.clone(),
    }
}

#[derive(Debug)]
pub struct Binding {
    pub schema_version: Option<u32>,
    pub config: Config,
    pub team: String,
    pub host_binding: HostBindingState,
    pub dispatcher: Member,
    pub worker: Member,
    /// Optional non-shared-filesystem remote peer endpoint descriptor (Schema v2, Issue #156).
    pub remote: Option<crate::remote::RemotePeerBinding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingV1 {
    #[serde(default)]
    schema_version: Option<u32>,
    config: ConfigV1,
    team: String,
    socket_device: u64,
    socket_inode: u64,
    dispatcher: MemberV1,
    worker: MemberV1,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindingV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schema_version: Option<u32>,
    config: ConfigV2,
    team: String,
    host_binding: HostBindingState,
    dispatcher: MemberV2,
    worker: MemberV2,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote: Option<crate::remote::RemotePeerBinding>,
}

fn binding_from_v1(v1: BindingV1) -> std::result::Result<Binding, String> {
    let config = msg_config_from_v1(v1.config)?;
    let host_binding =
        HostBindingState::for_runtime(&config.runtime, v1.socket_device, v1.socket_inode);
    let dispatcher = member_from_v1(v1.dispatcher, &config.runtime)?;
    let worker = member_from_v1(v1.worker, &config.runtime)?;
    Ok(Binding {
        schema_version: v1.schema_version,
        config,
        team: v1.team,
        host_binding,
        dispatcher,
        worker,
        remote: None,
    })
}

fn binding_from_v2(v2: BindingV2) -> std::result::Result<Binding, String> {
    let config = msg_config_from_v2(v2.config)?;
    check_binding_v2_runtime(
        &config,
        &v2.host_binding,
        &v2.dispatcher.host_member,
        &v2.worker.host_member,
    )?;
    let dispatcher = member_from_v2(v2.dispatcher);
    let worker = member_from_v2(v2.worker);
    if let Some(ref remote) = v2.remote {
        remote.validate().map_err(|e| e.to_string())?;
        validate_remote_roles(remote, &dispatcher, &worker).map_err(|e| e.to_string())?;
    }
    Ok(Binding {
        schema_version: v2.schema_version,
        config,
        team: v2.team,
        host_binding: v2.host_binding,
        dispatcher,
        worker,
        remote: v2.remote,
    })
}

fn check_binding_v2_runtime(
    config: &Config,
    host_binding: &HostBindingState,
    dispatcher: &HostMemberState,
    worker: &HostMemberState,
) -> std::result::Result<(), String> {
    if !host_binding.matches_runtime(&config.runtime) {
        return Err("binding host_binding does not match config.runtime".into());
    }
    if config
        .host_spec
        .as_ref()
        .is_some_and(|spec| !spec.matches_runtime(&config.runtime))
    {
        return Err("binding config.host_spec does not match config.runtime".into());
    }
    if !dispatcher.matches_runtime(&config.runtime) || !worker.matches_runtime(&config.runtime) {
        return Err("binding member host_member does not match config.runtime".into());
    }
    Ok(())
}

impl Serialize for Binding {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let wire = BindingV2 {
            schema_version: serialize_schema_version(self.schema_version),
            config: ConfigV2 {
                runtime: self.config.runtime.clone(),
                runtime_binary: self.config.runtime_binary.clone(),
                socket: wire_socket(&self.config.socket),
                feedback_registry: self.config.feedback_registry.clone(),
                team_config: self.config.team_config.clone(),
                worker_constraint: self.config.worker_constraint.clone(),
                host_spec: self.config.host_spec.clone(),
                dispatcher: self.config.dispatcher.clone(),
                worker: self.config.worker.clone(),
            },
            team: self.team.clone(),
            host_binding: self.host_binding.clone(),
            dispatcher: member_to_v2(&self.dispatcher),
            worker: member_to_v2(&self.worker),
            remote: self.remote.clone(),
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Binding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserialize_versioned(deserializer, "binding", binding_from_v1, binding_from_v2)
    }
}

impl Config {
    pub fn adapter(&self) -> HostAdapter {
        HostAdapter::for_runtime(&self.runtime)
    }

    pub fn core_id(&self) -> Option<&str> {
        self.host_spec.as_ref().and_then(HostMessageConfig::core_id)
    }

    pub fn core_version(&self) -> Option<&str> {
        self.host_spec
            .as_ref()
            .and_then(HostMessageConfig::core_version)
    }

    pub fn orca_environment(&self) -> Option<&str> {
        self.host_spec
            .as_ref()
            .and_then(HostMessageConfig::orca_environment)
    }

    pub fn orca_runtime_id(&self) -> Option<&str> {
        self.host_spec
            .as_ref()
            .and_then(HostMessageConfig::orca_runtime_id)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if let Some(path) = &self.team_config {
            crate::config::absolute(path)?;
        }
        for path in [&self.runtime_binary, &self.feedback_registry] {
            crate::config::absolute(path)?;
        }
        if self.dispatcher.handle == self.worker.handle {
            return Err("dispatcher and worker must have distinct terminal handles".into());
        }
        for path in [&self.dispatcher, &self.worker]
            .into_iter()
            .filter_map(|peer| peer.agent_executable.as_ref())
        {
            crate::config::absolute(path)?;
        }
        self.adapter().validate_message_config(self)
    }
}

impl Peer {
    pub(crate) fn validate_core(&self) -> Result<()> {
        crate::app::component(&self.handle)?;
        crate::config::absolute(
            self.agent_executable
                .as_deref()
                .ok_or("core Agent executable required")?,
        )
    }
}

impl Binding {
    pub fn adapter(&self) -> HostAdapter {
        self.config.adapter()
    }

    pub fn socket_device(&self) -> u64 {
        self.host_binding.socket_id().0
    }

    pub fn socket_inode(&self) -> u64 {
        self.host_binding.socket_id().1
    }

    /// Add the missing running-team source without recapturing native sessions or routes.
    pub fn attach_source(&mut self, path: PathBuf) -> Result<()> {
        validate_schema_version(self.schema_version, "binding")?;
        if self.config.team_config.is_some() {
            return Err("binding already has a running team configuration source".into());
        }
        super::constraint::load(self, &path)?;
        self.config.team_config = Some(path);
        Ok(())
    }

    /// Capture and verify one endpoint (dispatcher or worker) for role-attributed preflight.
    pub(crate) fn verify_peer(
        mut config: Config,
        is_dispatcher: bool,
        transport: &impl Transport,
    ) -> Result<Member> {
        config.validate()?;
        config
            .adapter()
            .verify_binding_endpoint(&mut config, transport)?;
        let peer = if is_dispatcher {
            &config.dispatcher
        } else {
            &config.worker
        };
        capture(&config, peer, transport)
    }

    pub fn bind(mut config: Config, transport: &impl Transport) -> Result<Self> {
        config.validate()?;
        let host_binding = config
            .adapter()
            .prepare_binding_endpoint(&mut config, transport)?;
        let dispatcher = capture(&config, &config.dispatcher, transport)?;
        let worker = capture(&config, &config.worker, transport)?;
        same_team(&dispatcher.context, &worker.context)?;
        let result = Self {
            schema_version: Some(CURRENT_SCHEMA_VERSION),
            team: dispatcher.context.registration.team.clone(),
            config,
            host_binding,
            dispatcher,
            worker,
            remote: None,
        };
        result.guard()?;
        Ok(result)
    }

    /// Return this host's local member (for remote bindings, honors `remote.local_side`).
    pub fn local_member(&self) -> &Member {
        match self.remote.as_ref().map(|r| r.local_side) {
            Some(crate::remote::RemoteLocalSide::Worker) => &self.worker,
            _ => &self.dispatcher,
        }
    }

    /// Resolve the local target member for `crewmoor receive` against `(target_host_id, target_role)`.
    pub fn local_member_for_receive(&self, host_id: &str, role: &str) -> Result<&Member> {
        if let Some(remote) = &self.remote {
            if remote.local_address.host_id != host_id || remote.local_address.role != role {
                return Err(format!(
                    "target binding local endpoint {} disagrees with receive target {host_id}/{role}",
                    remote.local_address.display_short()
                )
                .into());
            }
            return Ok(self.local_member());
        }
        self.member(role)
    }

    /// Effective binding identifier (explicit remote `binding_id` or canonical local tuple).
    pub fn effective_binding_id(&self) -> String {
        match &self.remote {
            Some(remote) => remote.binding_id.clone(),
            None => super::dedup::binding_id(self),
        }
    }

    pub fn dispatcher_host(&self) -> Option<&str> {
        let remote = self.remote.as_ref()?;
        match remote.local_side {
            crate::remote::RemoteLocalSide::Dispatcher => Some(&remote.local_address.host_id),
            crate::remote::RemoteLocalSide::Worker => Some(&remote.remote_address.host_id),
        }
    }

    pub fn worker_host(&self) -> Option<&str> {
        let remote = self.remote.as_ref()?;
        match remote.local_side {
            crate::remote::RemoteLocalSide::Dispatcher => Some(&remote.remote_address.host_id),
            crate::remote::RemoteLocalSide::Worker => Some(&remote.local_address.host_id),
        }
    }

    pub fn dispatcher_session_ref(&self) -> Option<&str> {
        match &self.remote {
            Some(remote) => match remote.local_side {
                crate::remote::RemoteLocalSide::Dispatcher => self
                    .dispatcher
                    .native_session
                    .as_deref()
                    .or(remote.local_address.session_ref.as_deref()),
                crate::remote::RemoteLocalSide::Worker => remote
                    .remote_address
                    .session_ref
                    .as_deref()
                    .or(self.dispatcher.native_session.as_deref()),
            },
            None => self.dispatcher.native_session.as_deref(),
        }
    }

    pub fn worker_session_ref(&self) -> Option<&str> {
        match &self.remote {
            Some(remote) => match remote.local_side {
                crate::remote::RemoteLocalSide::Dispatcher => remote
                    .remote_address
                    .session_ref
                    .as_deref()
                    .or(self.worker.native_session.as_deref()),
                crate::remote::RemoteLocalSide::Worker => self
                    .worker
                    .native_session
                    .as_deref()
                    .or(remote.local_address.session_ref.as_deref()),
            },
            None => self.worker.native_session.as_deref(),
        }
    }

    pub fn remote_member(&self) -> Option<&Member> {
        let remote = self.remote.as_ref()?;
        Some(match remote.local_side {
            crate::remote::RemoteLocalSide::Dispatcher => &self.worker,
            crate::remote::RemoteLocalSide::Worker => &self.dispatcher,
        })
    }

    pub fn member(&self, role: &str) -> Result<&Member> {
        [&self.dispatcher, &self.worker]
            .into_iter()
            .find(|member| member.context.registration.role == role)
            .ok_or_else(|| "role is not in this fixed pair".into())
    }

    pub fn guard(&self) -> Result<()> {
        validate_schema_version(self.schema_version, "binding")?;
        if let Some(ref remote) = self.remote {
            remote.validate()?;
            validate_remote_roles(remote, &self.dispatcher, &self.worker)?;
        }
        self.adapter().guard_binding_socket(self)
    }

    /// The Agent's Hook facts come first; container fields are only an extra check.
    pub fn check(&self, member: &Member, transport: &impl Transport) -> Result<()> {
        crate::feedback::require_unchanged(&self.config.feedback_registry, &member.context)?;
        crate::opencode::binding::check(&self.config, member, transport.remaining())?;
        let value = get(&self.config, &member.handle, transport)?;
        self.adapter()
            .verify_member(&self.config, member, &value, transport)
    }

    pub fn verify(&self, member: &Member, value: &serde_json::Value) -> Result<()> {
        self.adapter().verify_member_snapshot(member, value)
    }
}

fn validate_remote_roles(
    remote: &crate::remote::RemotePeerBinding,
    dispatcher: &Member,
    worker: &Member,
) -> Result<()> {
    let (local_member, remote_member) = match remote.local_side {
        crate::remote::RemoteLocalSide::Dispatcher => (dispatcher, worker),
        crate::remote::RemoteLocalSide::Worker => (worker, dispatcher),
    };
    if remote.local_address.role != local_member.context.registration.role {
        return Err("remote.local_address.role does not match local bound member role".into());
    }
    if remote.remote_address.role != remote_member.context.registration.role {
        return Err("remote.remote_address.role does not match remote bound member role".into());
    }
    Ok(())
}

fn same_team(dispatcher: &Context, worker: &Context) -> Result<()> {
    if dispatcher.registration.team != worker.registration.team {
        return Err("both roles must belong to the same team".into());
    }
    if dispatcher.registration.role == worker.registration.role {
        return Err("dispatcher and worker must have distinct roles".into());
    }
    Ok(())
}

fn capture(config: &Config, peer: &Peer, transport: &impl Transport) -> Result<Member> {
    let (context, session) = capture_context(config, peer)?;
    let value = get(config, &peer.handle, transport)?;
    let opencode = crate::opencode::binding::capture(config, &context, peer)?;
    config.adapter().bind_member(
        config,
        crate::host::BindMemberInput {
            context,
            session,
            peer,
            snapshot: &value,
            opencode,
        },
        transport,
    )
}

fn capture_context(config: &Config, peer: &Peer) -> Result<(Context, String)> {
    let context = model::load(&config.feedback_registry, &peer.instance)?;
    let session = crate::feedback::registered_session(&config.feedback_registry, &context)?
        .ok_or("native session not registered yet; bind after native association")?;
    crate::feedback::require_unchanged(&config.feedback_registry, &context)?;
    Ok((context, session))
}

fn default_runtime() -> Runtime {
    Runtime::Tui
}

pub(crate) fn get(
    config: &Config,
    handle: &str,
    transport: &impl Transport,
) -> Result<serde_json::Value> {
    config
        .adapter()
        .get_member_snapshot(config, handle, transport)
}
