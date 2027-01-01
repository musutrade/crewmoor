use crate::{Result, config::Config, process::Identity};
use serde::{Deserialize, Serialize};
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
#[derive(Debug, Deserialize, Serialize)]
pub struct Record {
    pub crewmoor_version: String,
    pub config: Config,
    pub owner: String,
    pub session: String,
    pub root: PathBuf,
    pub phase: Phase,
    pub container_id: Option<String>,
    pub server: Option<Identity>,
    pub socket_inode: Option<u64>,
    pub handle: Option<String>,
    pub terminal_id: Option<String>,
    pub workspace_id: Option<String>,
    /// TUI tab returned with this role's pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    /// TUI: whether CrewMoor created this workspace; absent in older records,
    /// which always created their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_owned: Option<bool>,
    pub created_ms: Option<u64>,
    pub agent_process: Option<Identity>,
    /// Executable image selected at launch; absent in records saved before #78.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_image: Option<crate::process::Executable>,
    /// Native Agent executable image when distinct from `agent_image` (OpenCode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_image: Option<crate::process::Executable>,
    /// Pre-launch read-only CLI `--version` observation (not a running-process self-report).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_agent_cli_version: Option<String>,
    pub terminal_process: Option<Identity>,
    pub core_holders: Option<Vec<crate::holders::Holder>>,
    pub ending_process: Option<Identity>,
    pub accepted: Option<bool>,
    #[serde(default)]
    pub request_issued: bool,
    pub request_error: Option<String>,
    pub native_name: Option<String>,
    #[serde(default)]
    pub process_verified: bool,
    pub agent_status: String,
    pub server_owned: bool,
    pub binding_scope: String,
    pub app_terminal: Option<String>,
    pub project: Option<crate::project::Project>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode_native: Option<serde_json::Value>,
}
impl Record {
    pub fn prepare(mut config: Config, root: &Path) -> Result<Self> {
        config.validate()?;
        config.cwd = config.cwd.canonicalize()?;
        root_length(&config, root)?;
        fs::DirBuilder::new().mode(0o700).create(root)?;
        let owner = uuid::Uuid::new_v4().simple().to_string();
        let server_owned = config.app.is_none() && config.host.is_none();
        let session = session(&config, &owner);
        let binding_scope = scope(&config, server_owned).into();
        let result = Self {
            crewmoor_version: env!("CARGO_PKG_VERSION").into(),
            session,
            config,
            owner,
            root: root.canonicalize()?,
            phase: Phase::Prepared,
            container_id: None,
            server: None,
            socket_inode: None,
            handle: None,
            terminal_id: None,
            workspace_id: None,
            tab_id: None,
            workspace_owned: None,
            created_ms: None,
            agent_process: None,
            agent_image: None,
            native_image: None,
            observed_agent_cli_version: None,
            terminal_process: None,
            core_holders: None,
            ending_process: None,
            accepted: None,
            request_issued: false,
            request_error: None,
            native_name: None,
            process_verified: false,
            agent_status: "unknown".into(),
            server_owned,
            binding_scope,
            app_terminal: None,
            project: None,
            opencode_native: None,
        };
        if let Err(error) = result.save().and_then(|()| result.bind()) {
            let _ = fs::remove_dir_all(root);
            return Err(error);
        }
        Ok(result)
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
        if record.root != root.canonicalize()? {
            return Err("state root mismatch".into());
        }
        Ok(record)
    }
    pub fn socket(&self) -> PathBuf {
        if let Some(app) = &self.config.app {
            return app.socket.clone();
        }
        if let Some(host) = &self.config.host {
            return host.socket.clone();
        }
        match self.config.runtime {
            crate::config::Runtime::Core => self
                .config
                .endpoint_dir
                .as_ref()
                .map(|dir| dir.join(format!("{}.sock", self.session)))
                .unwrap_or_else(|| self.root.join("runtime.sock")),
            crate::config::Runtime::Tui => self
                .root
                .join("config/herdr/sessions")
                .join(&self.session)
                .join("herdr.sock"),
        }
    }
    pub fn capture_socket(&mut self) -> Result<()> {
        UnixStream::connect(self.socket())?;
        self.socket_inode = Some(fs::metadata(self.socket())?.ino());
        Ok(())
    }
    pub fn guard(&self) -> Result<()> {
        if self.server_owned != (self.config.app.is_none() && self.config.host.is_none()) {
            return Err("server ownership disagrees with launch mode".into());
        }
        self.binding()?;
        self.same_server()?;
        if Some(fs::metadata(self.socket())?.ino()) != self.socket_inode {
            return Err("socket instance changed".into());
        }
        Ok(())
    }
    /// An external TUI host has no recorded process; its socket inode is the identity.
    fn same_server(&self) -> Result<()> {
        if self.config.host.is_some() {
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
        if self.config.host.is_some() {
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
    if config.host.is_none() && config.app.is_none() && root.as_os_str().len() > 45 {
        return Err("state root must be <=45 bytes for native Unix sockets".into());
    }
    Ok(())
}
fn session(config: &Config, owner: &str) -> String {
    if let Some(app) = &config.app {
        return app.session.clone();
    }
    if config.host.is_some() {
        return "host".into();
    }
    format!("cm-{}", &owner[..12])
}
fn scope(config: &Config, server_owned: bool) -> &'static str {
    if server_owned {
        "instance"
    } else if config.host.is_some() {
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
        let file = open_lock(root)?;
        let deadline = std::time::Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { file }),
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(error) => return Err(error.into()),
            }
        }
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
