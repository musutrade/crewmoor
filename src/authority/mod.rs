//! Opt-in, fail-closed Linux x86-64 Rattle Authority (`CMRA` v1) host runtime.
//!
//! When `CREWMOOR_RATTLE_AUTHORITY*` environment variables are unset, all
//! decision entrypoints execute the isomorphic pure Rust kernels in
//! `crate::decisions` directly with zero subprocess overhead.
//!
//! When configured (`enforce` or `shadow` mode), every decision batch launches
//! the verified pure Rattle ELF via a TOCTOU-free Linux `sealed memfd` chain,
//! exchanges one length-prefixed `CMRA` v1 frame over `stdin -> stdout`, reaps
//! the short-lived subprocess cleanly, and fails closed on any integrity,
//! protocol, timeout, exit-status, or shadow-parity violation.

pub mod client;
pub mod codec;
pub mod runtime;
pub mod sha256;
pub mod spawn;

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// Path to the verified pure Rattle `CMRA` v1 ELF binary.
pub const ENV_AUTHORITY_BIN: &str = "CREWMOOR_RATTLE_AUTHORITY";
/// Optional pinned lowercase hex SHA-256 digest of the authority ELF.
pub const ENV_AUTHORITY_SHA256: &str = "CREWMOOR_RATTLE_AUTHORITY_SHA256";
/// Optional mode when [`ENV_AUTHORITY_BIN`] is set: `"enforce"` (default) or `"shadow"`.
pub const ENV_AUTHORITY_MODE: &str = "CREWMOOR_RATTLE_AUTHORITY_MODE";

/// `CMRA` wire protocol version supported by Phase 4 (`capability_matrix`).
pub const PROTOCOL_VERSION: u16 = 4;
/// Required capability bitmask: bit 0 = `//lifecycle`, bit 1 = `//message_protocol`,
/// bit 2 = `//policy_kernel`, bit 3 = `//journal_repair`, bit 4 = `//capability_matrix`.
pub const REQUIRED_CAPABILITIES: u16 = 0x001F;

/// Fail-closed error returned by the Rattle Authority client and runtime.
#[derive(Debug)]
pub enum RattleAuthorityError {
    NotRegularFile {
        path: PathBuf,
    },
    NotElfBinary {
        path: PathBuf,
    },
    InvalidExpectedSha256 {
        detail: String,
    },
    Sha256Mismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    SpawnFailed {
        path: PathBuf,
        source: io::Error,
    },
    Timeout {
        timeout: Duration,
    },
    ProtocolViolation(String),
    ShadowMismatch {
        op: String,
        detail: String,
    },
    Io(io::Error),
}

impl From<io::Error> for RattleAuthorityError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl fmt::Display for RattleAuthorityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(msg) = format_file_error(self) {
            return f.write_str(&msg);
        }
        f.write_str(&format_runtime_error(self))
    }
}

fn format_file_error(err: &RattleAuthorityError) -> Option<String> {
    match err {
        RattleAuthorityError::NotRegularFile { path } => Some(format!(
            "authority path is not a regular file: {}",
            path.display()
        )),
        RattleAuthorityError::NotElfBinary { path } => Some(format!(
            "authority file is not a pure ELF binary: {}",
            path.display()
        )),
        RattleAuthorityError::InvalidExpectedSha256 { detail } => Some(detail.clone()),
        RattleAuthorityError::Sha256Mismatch {
            path,
            expected,
            actual,
        } => Some(format!(
            "authority SHA-256 mismatch for {}: expected {expected}, got {actual}",
            path.display()
        )),
        _ => None,
    }
}

fn format_runtime_error(err: &RattleAuthorityError) -> String {
    match err {
        RattleAuthorityError::SpawnFailed { path, source } => {
            format!("failed to spawn authority {}: {source}", path.display())
        }
        RattleAuthorityError::Timeout { timeout } => {
            format!("authority RPC timed out after {}ms", timeout.as_millis())
        }
        RattleAuthorityError::ProtocolViolation(msg) => {
            format!("authority protocol error: {msg}")
        }
        RattleAuthorityError::ShadowMismatch { op, detail } => {
            format!("authority shadow mismatch in {op}: {detail}")
        }
        RattleAuthorityError::Io(io_err) => format!("authority I/O error: {io_err}"),
        _ => "authority error".into(),
    }
}

impl std::error::Error for RattleAuthorityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SpawnFailed { source, .. } => Some(source),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}
