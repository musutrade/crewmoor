//! Platform-specific configuration and state envelopes nested under Schema v2.
//!
//! Isolates Herdr TUI, Herdr Core, and Orca fields from the platform-agnostic core models
//! (`Config`, `Team`, `Role`, `Record`, `message::Config`, `message::Binding`, `message::Member`).

use crate::config::{Host, Runtime};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Host-specific launch configuration nested inside `Config::host_spec` (Schema v2).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostConfig {
    HerdrTui {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<Host>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team_workspace: Option<String>,
    },
    HerdrCore {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app: Option<crate::app::Binding>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_target: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team_project: Option<crate::project::Project>,
    },
    Orca {
        worktree: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
    },
}

impl HostConfig {
    pub fn matches_runtime(&self, runtime: &Runtime) -> bool {
        matches!(
            (self, runtime),
            (Self::HerdrTui { .. }, Runtime::Tui)
                | (Self::HerdrCore { .. }, Runtime::Core)
                | (Self::Orca { .. }, Runtime::Orca)
        )
    }

    pub fn tui_host(&self) -> Option<&Host> {
        match self {
            Self::HerdrTui { host, .. } => host.as_ref(),
            Self::HerdrCore { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn tui_host_mut(&mut self) -> Option<&mut Host> {
        match self {
            Self::HerdrTui { host, .. } => host.as_mut(),
            Self::HerdrCore { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn tui_workspace_label(&self) -> Option<&str> {
        match self {
            Self::HerdrTui {
                workspace_label, ..
            } => workspace_label.as_deref(),
            Self::HerdrCore { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn tui_team_workspace(&self) -> Option<&str> {
        match self {
            Self::HerdrTui { team_workspace, .. } => team_workspace.as_deref(),
            Self::HerdrCore { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn core_app(&self) -> Option<&crate::app::Binding> {
        match self {
            Self::HerdrCore { app, .. } => app.as_ref(),
            Self::HerdrTui { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn core_app_mut(&mut self) -> Option<&mut crate::app::Binding> {
        match self {
            Self::HerdrCore { app, .. } => app.as_mut(),
            Self::HerdrTui { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn core_app_target(&self) -> Option<&PathBuf> {
        match self {
            Self::HerdrCore { app_target, .. } => app_target.as_ref(),
            Self::HerdrTui { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn core_team_project(&self) -> Option<&crate::project::Project> {
        match self {
            Self::HerdrCore { team_project, .. } => team_project.as_ref(),
            Self::HerdrTui { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn orca_spec(&self) -> Option<(&str, Option<&str>)> {
        match self {
            Self::Orca {
                worktree,
                environment,
            } => Some((worktree.as_str(), environment.as_deref())),
            Self::HerdrTui { .. } | Self::HerdrCore { .. } => None,
        }
    }
}

/// Host-specific team configuration nested inside `Team::host_spec` (Schema v2).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostTeamConfig {
    HerdrTui {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<Host>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_label: Option<String>,
    },
    HerdrCore {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_target: Option<PathBuf>,
    },
    Orca {
        worktree: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
    },
}

impl HostTeamConfig {
    pub fn matches_runtime(&self, runtime: &Runtime) -> bool {
        matches!(
            (self, runtime),
            (Self::HerdrTui { .. }, Runtime::Tui)
                | (Self::HerdrCore { .. }, Runtime::Core)
                | (Self::Orca { .. }, Runtime::Orca)
        )
    }

    pub fn tui_host(&self) -> Option<&Host> {
        match self {
            Self::HerdrTui { host, .. } => host.as_ref(),
            Self::HerdrCore { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn tui_workspace_label(&self) -> Option<&str> {
        match self {
            Self::HerdrTui {
                workspace_label, ..
            } => workspace_label.as_deref(),
            Self::HerdrCore { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn core_app_target(&self) -> Option<&PathBuf> {
        match self {
            Self::HerdrCore { app_target } => app_target.as_ref(),
            Self::HerdrTui { .. } | Self::Orca { .. } => None,
        }
    }

    pub fn orca_spec(&self) -> Option<(&str, Option<&str>)> {
        match self {
            Self::Orca {
                worktree,
                environment,
            } => Some((worktree.as_str(), environment.as_deref())),
            Self::HerdrTui { .. } | Self::HerdrCore { .. } => None,
        }
    }
}

/// Host-specific per-role placement nested inside `Role::host_placement` (Schema v2).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RoleHostPlacement {
    HerdrTui {},
    HerdrCore {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_id: Option<String>,
    },
    Orca {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
}

impl RoleHostPlacement {
    pub fn matches_runtime(&self, runtime: &Runtime) -> bool {
        matches!(
            (self, runtime),
            (Self::HerdrTui {}, Runtime::Tui)
                | (Self::HerdrCore { .. }, Runtime::Core)
                | (Self::Orca { .. }, Runtime::Orca)
        )
    }

    pub fn core_tab_id(&self) -> Option<&str> {
        match self {
            Self::HerdrCore { tab_id } => tab_id.as_deref(),
            Self::HerdrTui {} | Self::Orca { .. } => None,
        }
    }

    pub fn orca_worktree(&self) -> Option<&str> {
        match self {
            Self::Orca { worktree } => worktree.as_deref(),
            Self::HerdrTui {} | Self::HerdrCore { .. } => None,
        }
    }
}

/// Host-specific persisted launch state nested inside `Record::host_state` (Schema v2).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostRecordState {
    HerdrTui {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        socket_inode: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_owned: Option<bool>,
    },
    HerdrCore {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        socket_inode: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        core_holders: Option<Vec<crate::holders::Holder>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_terminal: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<crate::project::Project>,
    },
    Orca {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_handle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
        #[serde(default)]
        worktree: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        incarnation_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pty_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_host_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old_host: Option<bool>,
    },
}

impl HostRecordState {
    pub fn matches_runtime(&self, runtime: &Runtime) -> bool {
        matches!(
            (self, runtime),
            (Self::HerdrTui { .. }, Runtime::Tui)
                | (Self::HerdrCore { .. }, Runtime::Core)
                | (Self::Orca { .. }, Runtime::Orca)
        )
    }

    pub fn default_for(runtime: &Runtime) -> Self {
        match runtime {
            Runtime::Tui => Self::HerdrTui {
                socket_inode: None,
                terminal_id: None,
                workspace_id: None,
                tab_id: None,
                workspace_owned: None,
            },
            Runtime::Core => Self::HerdrCore {
                socket_inode: None,
                core_holders: None,
                app_terminal: None,
                project: None,
            },
            Runtime::Orca => Self::Orca {
                terminal_handle: None,
                environment: None,
                worktree: String::new(),
                runtime_id: None,
                incarnation_id: None,
                worktree_id: None,
                pty_id: None,
                tab_id: None,
                execution_host_id: None,
                old_host: None,
            },
        }
    }

    pub fn socket_inode(&self) -> Option<u64> {
        match self {
            Self::HerdrTui { socket_inode, .. } | Self::HerdrCore { socket_inode, .. } => {
                *socket_inode
            }
            Self::Orca { .. } => None,
        }
    }

    pub fn set_socket_inode(&mut self, ino: Option<u64>) {
        match self {
            Self::HerdrTui { socket_inode, .. } | Self::HerdrCore { socket_inode, .. } => {
                *socket_inode = ino;
            }
            Self::Orca { .. } => {}
        }
    }
}

/// Host-specific message channel config nested inside `message::Config::host_spec` (Schema v2).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostMessageConfig {
    HerdrTui {},
    HerdrCore {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        core_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        core_version: Option<String>,
    },
    Orca {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime_id: Option<String>,
    },
}

impl HostMessageConfig {
    pub fn matches_runtime(&self, runtime: &Runtime) -> bool {
        matches!(
            (self, runtime),
            (Self::HerdrTui {}, Runtime::Tui)
                | (Self::HerdrCore { .. }, Runtime::Core)
                | (Self::Orca { .. }, Runtime::Orca)
        )
    }

    pub fn core_id(&self) -> Option<&str> {
        match self {
            Self::HerdrCore { core_id, .. } => core_id.as_deref(),
            Self::HerdrTui {} | Self::Orca { .. } => None,
        }
    }

    pub fn core_version(&self) -> Option<&str> {
        match self {
            Self::HerdrCore { core_version, .. } => core_version.as_deref(),
            Self::HerdrTui {} | Self::Orca { .. } => None,
        }
    }

    pub fn orca_environment(&self) -> Option<&str> {
        match self {
            Self::Orca { environment, .. } => environment.as_deref(),
            Self::HerdrTui {} | Self::HerdrCore { .. } => None,
        }
    }

    pub fn orca_runtime_id(&self) -> Option<&str> {
        match self {
            Self::Orca { runtime_id, .. } => runtime_id.as_deref(),
            Self::HerdrTui {} | Self::HerdrCore { .. } => None,
        }
    }
}

/// Host-specific endpoint identity nested inside `message::Binding::host_binding` (Schema v2).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostBindingState {
    HerdrTui {
        socket_device: u64,
        socket_inode: u64,
    },
    HerdrCore {
        socket_device: u64,
        socket_inode: u64,
    },
    Orca {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime_id: Option<String>,
    },
}

impl HostBindingState {
    pub fn matches_runtime(&self, runtime: &Runtime) -> bool {
        matches!(
            (self, runtime),
            (Self::HerdrTui { .. }, Runtime::Tui)
                | (Self::HerdrCore { .. }, Runtime::Core)
                | (Self::Orca { .. }, Runtime::Orca)
        )
    }

    pub fn for_runtime(runtime: &Runtime, socket_device: u64, socket_inode: u64) -> Self {
        match runtime {
            Runtime::Tui => Self::HerdrTui {
                socket_device,
                socket_inode,
            },
            Runtime::Core => Self::HerdrCore {
                socket_device,
                socket_inode,
            },
            Runtime::Orca => Self::Orca {
                environment: None,
                runtime_id: None,
            },
        }
    }

    pub fn socket_id(&self) -> (u64, u64) {
        match self {
            Self::HerdrTui {
                socket_device,
                socket_inode,
            }
            | Self::HerdrCore {
                socket_device,
                socket_inode,
            } => (*socket_device, *socket_inode),
            Self::Orca { .. } => (0, 0),
        }
    }
}

/// Host-specific bound member identity nested inside `message::Member::host_member` (Schema v2).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostMemberState {
    HerdrTui {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        terminal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        process: Option<crate::process::Identity>,
    },
    HerdrCore {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        core: Option<crate::message::core::Identity>,
    },
    Orca {
        terminal_handle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        incarnation_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pty_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_host_id: Option<String>,
    },
}

impl HostMemberState {
    pub fn matches_runtime(&self, runtime: &Runtime) -> bool {
        matches!(
            (self, runtime),
            (Self::HerdrTui { .. }, Runtime::Tui)
                | (Self::HerdrCore { .. }, Runtime::Core)
                | (Self::Orca { .. }, Runtime::Orca)
        )
    }
}
