use crate::{
    Result,
    config::{Config, deserialize_versioned, serialize_schema_version},
    host::spec::HostRecordState,
    process::Identity,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    fs,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
};
/// Recorded lifecycle phase of a CrewMoor-managed launch.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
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
impl Phase {
    pub fn as_decision(self) -> crate::decisions::lifecycle::Phase {
        crate::decisions::lifecycle::Phase::from_tag(self as u8)
            .unwrap_or(crate::decisions::lifecycle::Phase::UnknownOutcome)
    }
    pub fn is_stopped(self) -> bool {
        crate::decisions::lifecycle::phase_is_stopped(self.as_decision())
    }
}

#[derive(Debug)]
pub struct Record {
    pub schema_version: Option<u32>,
    pub crewmoor_version: String,
    pub config: Config,
    pub owner: String,
    pub session: String,
    pub root: PathBuf,
    pub phase: Phase,
    pub container_id: Option<String>,
    pub server: Option<Identity>,
    pub handle: Option<String>,
    pub created_ms: Option<u64>,
    pub agent_process: Option<Identity>,
    /// Executable image selected at launch; absent in records saved before #78.
    pub agent_image: Option<crate::process::Executable>,
    /// Native Agent executable image when distinct from `agent_image` (OpenCode).
    pub native_image: Option<crate::process::Executable>,
    /// Pre-launch read-only CLI `--version` observation (not a running-process self-report).
    pub observed_agent_cli_version: Option<String>,
    pub terminal_process: Option<Identity>,
    pub ending_process: Option<Identity>,
    pub accepted: Option<bool>,
    pub request_issued: bool,
    pub request_error: Option<String>,
    pub native_name: Option<String>,
    pub process_verified: bool,
    pub agent_status: String,
    pub server_owned: bool,
    pub binding_scope: String,
    pub opencode_native: Option<serde_json::Value>,
    /// Nested host-specific launch ownership state (Schema v2).
    pub host_state: HostRecordState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordV1 {
    #[serde(default)]
    schema_version: Option<u32>,
    crewmoor_version: String,
    config: Config,
    owner: String,
    session: String,
    root: PathBuf,
    phase: Phase,
    container_id: Option<String>,
    server: Option<Identity>,
    socket_inode: Option<u64>,
    handle: Option<String>,
    terminal_id: Option<String>,
    workspace_id: Option<String>,
    #[serde(default)]
    tab_id: Option<String>,
    #[serde(default)]
    workspace_owned: Option<bool>,
    created_ms: Option<u64>,
    agent_process: Option<Identity>,
    #[serde(default)]
    agent_image: Option<crate::process::Executable>,
    #[serde(default)]
    native_image: Option<crate::process::Executable>,
    #[serde(default)]
    observed_agent_cli_version: Option<String>,
    terminal_process: Option<Identity>,
    core_holders: Option<Vec<crate::holders::Holder>>,
    ending_process: Option<Identity>,
    accepted: Option<bool>,
    #[serde(default)]
    request_issued: bool,
    request_error: Option<String>,
    native_name: Option<String>,
    #[serde(default)]
    process_verified: bool,
    agent_status: String,
    server_owned: bool,
    binding_scope: String,
    app_terminal: Option<String>,
    project: Option<crate::project::Project>,
    #[serde(default)]
    opencode_native: Option<serde_json::Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RecordV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    schema_version: Option<u32>,
    crewmoor_version: String,
    config: Config,
    owner: String,
    session: String,
    root: PathBuf,
    phase: Phase,
    container_id: Option<String>,
    server: Option<Identity>,
    handle: Option<String>,
    created_ms: Option<u64>,
    agent_process: Option<Identity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_image: Option<crate::process::Executable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_image: Option<crate::process::Executable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed_agent_cli_version: Option<String>,
    terminal_process: Option<Identity>,
    ending_process: Option<Identity>,
    accepted: Option<bool>,
    #[serde(default)]
    request_issued: bool,
    request_error: Option<String>,
    native_name: Option<String>,
    #[serde(default)]
    process_verified: bool,
    agent_status: String,
    server_owned: bool,
    binding_scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opencode_native: Option<serde_json::Value>,
    host_state: HostRecordState,
}

fn record_from_v1(v1: RecordV1) -> std::result::Result<Record, String> {
    let host_state = match v1.config.runtime {
        crate::config::Runtime::Tui => HostRecordState::HerdrTui {
            socket_inode: v1.socket_inode,
            terminal_id: v1.terminal_id,
            workspace_id: v1.workspace_id,
            tab_id: v1.tab_id,
            workspace_owned: v1.workspace_owned,
        },
        crate::config::Runtime::Core => HostRecordState::HerdrCore {
            socket_inode: v1.socket_inode,
            core_holders: v1.core_holders,
            app_terminal: v1.app_terminal,
            project: v1.project,
        },
        crate::config::Runtime::Orca => {
            return Err("runtime=orca record requires schema_version = 2".into());
        }
    };
    Ok(Record {
        schema_version: v1.schema_version,
        crewmoor_version: v1.crewmoor_version,
        config: v1.config,
        owner: v1.owner,
        session: v1.session,
        root: v1.root,
        phase: v1.phase,
        container_id: v1.container_id,
        server: v1.server,
        handle: v1.handle,
        created_ms: v1.created_ms,
        agent_process: v1.agent_process,
        agent_image: v1.agent_image,
        native_image: v1.native_image,
        observed_agent_cli_version: v1.observed_agent_cli_version,
        terminal_process: v1.terminal_process,
        ending_process: v1.ending_process,
        accepted: v1.accepted,
        request_issued: v1.request_issued,
        request_error: v1.request_error,
        native_name: v1.native_name,
        process_verified: v1.process_verified,
        agent_status: v1.agent_status,
        server_owned: v1.server_owned,
        binding_scope: v1.binding_scope,
        opencode_native: v1.opencode_native,
        host_state,
    })
}

fn record_from_v2(v2: RecordV2) -> std::result::Result<Record, String> {
    if !v2.host_state.matches_runtime(&v2.config.runtime) {
        return Err("record host_state does not match config.runtime".into());
    }
    if let Some(spec) = &v2.config.host_spec
        && !spec.matches_runtime(&v2.config.runtime)
    {
        return Err("record config.host_spec does not match config.runtime".into());
    }
    Ok(Record {
        schema_version: v2.schema_version,
        crewmoor_version: v2.crewmoor_version,
        config: v2.config,
        owner: v2.owner,
        session: v2.session,
        root: v2.root,
        phase: v2.phase,
        container_id: v2.container_id,
        server: v2.server,
        handle: v2.handle,
        created_ms: v2.created_ms,
        agent_process: v2.agent_process,
        agent_image: v2.agent_image,
        native_image: v2.native_image,
        observed_agent_cli_version: v2.observed_agent_cli_version,
        terminal_process: v2.terminal_process,
        ending_process: v2.ending_process,
        accepted: v2.accepted,
        request_issued: v2.request_issued,
        request_error: v2.request_error,
        native_name: v2.native_name,
        process_verified: v2.process_verified,
        agent_status: v2.agent_status,
        server_owned: v2.server_owned,
        binding_scope: v2.binding_scope,
        opencode_native: v2.opencode_native,
        host_state: v2.host_state,
    })
}

impl Serialize for Record {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let wire = RecordV2 {
            schema_version: serialize_schema_version(self.schema_version),
            crewmoor_version: self.crewmoor_version.clone(),
            config: self.config.clone(),
            owner: self.owner.clone(),
            session: self.session.clone(),
            root: self.root.clone(),
            phase: self.phase,
            container_id: self.container_id.clone(),
            server: self.server.clone(),
            handle: self.handle.clone(),
            created_ms: self.created_ms,
            agent_process: self.agent_process.clone(),
            agent_image: self.agent_image.clone(),
            native_image: self.native_image.clone(),
            observed_agent_cli_version: self.observed_agent_cli_version.clone(),
            terminal_process: self.terminal_process.clone(),
            ending_process: self.ending_process.clone(),
            accepted: self.accepted,
            request_issued: self.request_issued,
            request_error: self.request_error.clone(),
            native_name: self.native_name.clone(),
            process_verified: self.process_verified,
            agent_status: self.agent_status.clone(),
            server_owned: self.server_owned,
            binding_scope: self.binding_scope.clone(),
            opencode_native: self.opencode_native.clone(),
            host_state: self.host_state.clone(),
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserialize_versioned(deserializer, "record", record_from_v1, record_from_v2)
    }
}

impl Record {
    pub fn prepare(mut config: Config, root: &Path) -> Result<Self> {
        config.validate()?;
        config.cwd = config.cwd.canonicalize()?;
        root_length(&config, root)?;
        fs::DirBuilder::new().mode(0o700).create(root)?;
        let owner = uuid::Uuid::new_v4().simple().to_string();
        let server_owned = !config.is_external_host();
        let session = session(&config, &owner);
        let binding_scope = scope(&config, server_owned).into();
        let host_state = HostRecordState::default_for(&config.runtime);
        let result = Self {
            schema_version: Some(crate::config::CURRENT_SCHEMA_VERSION),
            crewmoor_version: env!("CARGO_PKG_VERSION").into(),
            session,
            config,
            owner,
            root: root.canonicalize()?,
            phase: Phase::Prepared,
            container_id: None,
            server: None,
            handle: None,
            created_ms: None,
            agent_process: None,
            agent_image: None,
            native_image: None,
            observed_agent_cli_version: None,
            terminal_process: None,
            ending_process: None,
            accepted: None,
            request_issued: false,
            request_error: None,
            native_name: None,
            process_verified: false,
            agent_status: "unknown".into(),
            server_owned,
            binding_scope,
            opencode_native: None,
            host_state,
        };
        if let Err(error) = result.save().and_then(|()| result.bind()) {
            let _ = fs::remove_dir_all(root);
            return Err(error);
        }
        Ok(result)
    }

    pub fn socket_inode(&self) -> Option<u64> {
        self.host_state.socket_inode()
    }

    pub fn set_socket_inode(&mut self, ino: Option<u64>) {
        self.host_state.set_socket_inode(ino);
    }

    pub fn tui_terminal_id(&self) -> Option<&str> {
        match &self.host_state {
            HostRecordState::HerdrTui { terminal_id, .. } => terminal_id.as_deref(),
            HostRecordState::HerdrCore { .. } | HostRecordState::Orca { .. } => None,
        }
    }

    pub fn tui_workspace_id(&self) -> Option<&str> {
        match &self.host_state {
            HostRecordState::HerdrTui { workspace_id, .. } => workspace_id.as_deref(),
            HostRecordState::HerdrCore { .. } | HostRecordState::Orca { .. } => None,
        }
    }

    pub fn tui_tab_id(&self) -> Option<&str> {
        match &self.host_state {
            HostRecordState::HerdrTui { tab_id, .. } => tab_id.as_deref(),
            HostRecordState::HerdrCore { .. } | HostRecordState::Orca { .. } => None,
        }
    }

    pub fn tui_workspace_owned(&self) -> Option<bool> {
        match &self.host_state {
            HostRecordState::HerdrTui {
                workspace_owned, ..
            } => *workspace_owned,
            HostRecordState::HerdrCore { .. } | HostRecordState::Orca { .. } => None,
        }
    }

    pub fn core_holders(&self) -> Option<&[crate::holders::Holder]> {
        match &self.host_state {
            HostRecordState::HerdrCore { core_holders, .. } => core_holders.as_deref(),
            HostRecordState::HerdrTui { .. } | HostRecordState::Orca { .. } => None,
        }
    }

    pub fn core_app_terminal(&self) -> Option<&str> {
        match &self.host_state {
            HostRecordState::HerdrCore { app_terminal, .. } => app_terminal.as_deref(),
            HostRecordState::HerdrTui { .. } | HostRecordState::Orca { .. } => None,
        }
    }

    pub fn core_project(&self) -> Option<&crate::project::Project> {
        match &self.host_state {
            HostRecordState::HerdrCore { project, .. } => project.as_ref(),
            HostRecordState::HerdrTui { .. } | HostRecordState::Orca { .. } => None,
        }
    }

    pub fn orca_terminal_handle(&self) -> Option<&str> {
        match &self.host_state {
            HostRecordState::Orca {
                terminal_handle, ..
            } => terminal_handle.as_deref(),
            HostRecordState::HerdrTui { .. } | HostRecordState::HerdrCore { .. } => None,
        }
    }

    pub fn orca_environment(&self) -> Option<&str> {
        match &self.host_state {
            HostRecordState::Orca { environment, .. } => environment.as_deref(),
            HostRecordState::HerdrTui { .. } | HostRecordState::HerdrCore { .. } => None,
        }
    }

    pub fn orca_runtime_id(&self) -> Option<&str> {
        match &self.host_state {
            HostRecordState::Orca { runtime_id, .. } => runtime_id.as_deref(),
            HostRecordState::HerdrTui { .. } | HostRecordState::HerdrCore { .. } => None,
        }
    }

    pub fn orca_is_old_host(&self) -> bool {
        match &self.host_state {
            HostRecordState::Orca { old_host, .. } => *old_host == Some(true),
            HostRecordState::HerdrTui { .. } | HostRecordState::HerdrCore { .. } => false,
        }
    }

    pub fn save(&self) -> Result<()> {
        crate::fs_util::replace_atomic(
            &self.root,
            "record.json",
            &serde_json::to_vec_pretty(self)?,
            true,
        )
    }

    pub fn load(root: &Path) -> Result<Self> {
        let record: Self = serde_json::from_slice(&fs::read(root.join("record.json"))?)?;
        crate::config::validate_schema_version(record.schema_version, "record")?;
        if record.root != root.canonicalize()? {
            return Err("state root mismatch".into());
        }
        Ok(record)
    }

    pub fn socket(&self) -> PathBuf {
        self.config.adapter().record_socket(self)
    }

    pub fn capture_socket(&mut self) -> Result<()> {
        UnixStream::connect(self.socket())?;
        self.set_socket_inode(Some(fs::metadata(self.socket())?.ino()));
        Ok(())
    }

    pub fn guard(&self) -> Result<()> {
        self.config.adapter().guard_record(self)
    }

    /// An external TUI host has no recorded process; its socket inode is the identity.
    pub(crate) fn same_server(&self) -> Result<()> {
        if self.config.tui_host().is_some() {
            return Ok(());
        }
        crate::process::same_as(
            "host-server",
            self.server.as_ref().ok_or("missing server identity")?,
        )
    }

    pub fn lock(&self) -> Result<Lock> {
        Lock::take(&self.root)
    }

    /// Host mode shares one server per team, so the binding is per role inside the team's store.
    pub(crate) fn binding_path(&self) -> PathBuf {
        if self.config.tui_host().is_some() {
            return self
                .config
                .store
                .join(format!("{}.{}.json", self.config.team, self.config.role));
        }
        self.config.store.join(format!("{}.json", self.config.team))
    }

    fn binding_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(&self.owner, &self.root))?)
    }

    fn bind(&self) -> Result<()> {
        fs::create_dir_all(&self.config.store)?;
        crate::fs_util::write_new_atomic_synced(&self.binding_path(), &self.binding_bytes()?)
    }

    pub fn binding(&self) -> Result<()> {
        if fs::read(self.binding_path())? != self.binding_bytes()? {
            return Err("team is bound to another container".into());
        }
        Ok(())
    }

    /// Non-blocking, sanitized read-only check of the launch ownership binding file.
    pub(crate) fn verify_binding_readonly(&self) -> std::result::Result<(), &'static str> {
        let path = self.binding_path();
        check_binding_regular(&path)?;
        let actual = fs::read(&path).map_err(|_| "launch ownership binding unreadable")?;
        let expected = self
            .binding_bytes()
            .map_err(|_| "launch ownership binding encoding failed")?;
        if actual != expected {
            return Err("team is bound to another container");
        }
        Ok(())
    }

    pub fn release(&self) -> Result<()> {
        self.binding()?;
        fs::remove_file(self.binding_path())?;
        Ok(())
    }
}
fn check_binding_regular(path: &Path) -> std::result::Result<(), &'static str> {
    match fs::metadata(path) {
        Ok(meta) => require_binding_file(&meta),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err("launch ownership binding missing")
        }
        Err(_) => Err("launch ownership binding unreadable"),
    }
}
fn require_binding_file(meta: &fs::Metadata) -> std::result::Result<(), &'static str> {
    if !meta.is_file() {
        return Err("launch ownership binding is not a regular file");
    }
    Ok(())
}
/// Private sockets live under the state root; an external host's or App core's socket does not.
fn root_length(config: &Config, root: &Path) -> Result<()> {
    crate::config::absolute(root)?;
    if !config.is_external_host() && root.as_os_str().len() > 45 {
        return Err("state root must be <=45 bytes for native Unix sockets".into());
    }
    Ok(())
}
fn session(config: &Config, owner: &str) -> String {
    if let Some(app) = config.core_app() {
        return app.session.clone();
    }
    if config.tui_host().is_some() {
        return "host".into();
    }
    if config.orca_spec().is_some() {
        return "orca".into();
    }
    format!("cm-{}", &owner[..12])
}
fn scope(config: &Config, server_owned: bool) -> &'static str {
    if server_owned {
        "instance"
    } else if config.tui_host().is_some() {
        "workspace"
    } else {
        "terminal"
    }
}
pub struct Lock {
    file: fs::File,
}
impl Lock {
    /// Non-blocking kernel advisory lock; automatically released by the OS on process exit/SIGKILL.
    pub fn take(root: &Path) -> Result<Self> {
        let file = open_lock(root)?;
        file.try_lock()?;
        Ok(Self { file })
    }
    /// Bounded retry over `try_lock` for brief concurrent writers without permanent stale locks.
    pub fn acquire(root: &Path, wait: std::time::Duration) -> Result<Self> {
        let file = crate::fs_util::acquire_advisory_lock(
            &root.join("operation.lock"),
            wait,
            "operation lock",
        )?;
        Ok(Self { file })
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        // Explicit unlock releases the open file description immediately even if a
        // concurrent fork() still holds a pre-exec O_CLOEXEC duplicate descriptor.
        let _ = self.file.unlock();
    }
}
fn open_lock(root: &Path) -> Result<fs::File> {
    Ok(fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join("operation.lock"))?)
}
