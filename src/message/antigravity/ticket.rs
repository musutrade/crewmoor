use super::{INPUT_LIMIT, Outcome, wake::address};
use crate::{
    Result,
    message::{NotStarted, SUBMISSION_UNCONFIRMED},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

pub(super) const PROMPT_PREFIX: &str = "CM-";
pub(super) const TOKEN_LENGTH: usize = 32;
/// Shared with the PreInvocation Hook through the explicit feedback registry, never `/tmp`.
pub const TICKET_DIRECTORY: &str = "agy-tickets";
pub(super) const PENDING: &str = "pending";
pub(super) const CLAIMED: &str = "claimed";
pub(super) const REFUSED: &str = "refused";
const STAGING: &str = "new";
pub(super) const SOCKET: &str = "sock";
/// Settled ticket records stay inspectable for this long before opportunistic removal.
pub(super) const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) const UNCLAIMED: &str = "Antigravity Hook did not claim the ticket and no native report showed the receiver working; ticket revoked; task not released";
pub(super) const REFUSED_ERROR: &str =
    "Antigravity Hook reported a different instance or conversation; task not released";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    pub(super) recipient_instance: String,
    pub(super) expected_conversation_id: String,
    pub(super) message_id: String,
    pub(super) envelope: String,
    pub(super) created_ms: u64,
    pub(super) expires_ms: u64,
}
impl Pending {
    pub(super) fn matches(&self, instance: &str, conversation: &str) -> bool {
        self.recipient_instance == instance && self.expected_conversation_id == conversation
    }
}

pub(super) struct Ticket {
    pub(super) directory: PathBuf,
    pub(super) token: String,
}
impl Ticket {
    pub(super) fn name(&self, kind: &str) -> String {
        format!("{}.{kind}", self.token)
    }
    pub(super) fn path(&self, kind: &str) -> PathBuf {
        self.directory.join(self.name(kind))
    }
    pub(super) fn prompt(&self) -> String {
        format!("{PROMPT_PREFIX}{}", self.token)
    }
    pub(super) fn publish(&self, pending: &Pending) -> Result<()> {
        let staging = self.path(STAGING);
        let result = write_staging(&staging, pending)
            .and_then(|()| Ok(fs::rename(&staging, self.path(PENDING))?));
        if result.is_err() {
            let _ = fs::remove_file(&staging);
        }
        result
    }
    pub(super) fn is_settled(&self) -> bool {
        self.path(CLAIMED).exists() || self.path(REFUSED).exists()
    }
    /// Atomically withdraw the pending ticket. `None` proves no Hook can ever release it.
    fn revoke(&self) -> Result<Option<Outcome>> {
        match fs::remove_file(self.path(PENDING)) {
            Ok(()) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.settled(),
            Err(error) => Err(format!(
                "{SUBMISSION_UNCONFIRMED}: Antigravity ticket not revoked ({error}); do not automatically resend"
            )
            .into()),
        }
    }
    fn settled(&self) -> Result<Option<Outcome>> {
        if self.path(CLAIMED).exists() {
            return Ok(Some(Outcome::Injected));
        }
        if self.path(REFUSED).exists() {
            return Err(REFUSED_ERROR.into());
        }
        Ok(None)
    }
    /// Trigger failed: nothing may be released later.
    pub(super) fn withdraw(&self, error: Box<dyn std::error::Error>) -> Result<Outcome> {
        match self.revoke()? {
            Some(outcome) => Ok(outcome),
            None if error.is::<NotStarted>() => Err(error),
            None => Err(format!("{error}; Antigravity ticket revoked; task not released").into()),
        }
    }
    /// The synchronous window is over. A working receiver keeps its queued ticket.
    pub(super) fn settle(&self, working: bool) -> Result<Outcome> {
        if let Some(outcome) = self.settled()? {
            return Ok(outcome);
        }
        if working {
            return Ok(Outcome::Queued);
        }
        self.revoke()?.ok_or_else(|| UNCLAIMED.into())
    }
    /// Hook side: move the pending ticket to its final state. Only one rename can succeed.
    pub(super) fn finish(&self, kind: &str) -> bool {
        fs::rename(self.path(PENDING), self.path(kind)).is_ok()
    }
    pub(super) fn read(&self) -> Result<Pending> {
        read_pending(&self.path(PENDING))
    }
    pub(super) fn wake(&self) {
        let Ok(handle) = fs::File::open(&self.directory) else {
            return;
        };
        // The sender may already have returned. Its ticket state is on disk either way.
        let _ = UnixStream::connect(address(&self.directory, &handle, &self.name(SOCKET)));
    }
}

fn write_staging(staging: &Path, pending: &Pending) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(staging)?;
    file.write_all(&serde_json::to_vec(pending)?)?;
    Ok(())
}

pub(super) fn ticket_directory(registry: &Path) -> Result<PathBuf> {
    let directory = registry.join(TICKET_DIRECTORY);
    if let Err(error) = fs::DirBuilder::new().mode(0o700).create(&directory)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error.into());
    }
    private(&directory)?;
    Ok(directory)
}

pub(super) fn private(directory: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(directory)?;
    // SAFETY: this POSIX getter reads the current effective user ID and has no arguments.
    let local_user = unsafe { libc::geteuid() };
    if !metadata.is_dir() || metadata.uid() != local_user || metadata.mode() & 0o077 != 0 {
        return Err("Antigravity ticket directory is not private".into());
    }
    Ok(())
}

/// Opportunistic removal of long-settled or abandoned ticket files.
pub(super) fn sweep(directory: &Path) {
    let Some(horizon) = SystemTime::now().checked_sub(RETENTION) else {
        return;
    };
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified < horizon);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Revoke every unclaimed ticket addressed to `instance`, e.g. when its team stops.
/// Returns how many pending tickets were withdrawn; a claimed ticket is never touched.
pub fn revoke_instance(registry: &Path, instance: &str) -> Result<usize> {
    let entries = match fs::read_dir(registry.join(TICKET_DIRECTORY)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        entries => entries?,
    };
    let mut revoked = 0;
    for entry in entries {
        if revoke_entry(&entry?.path(), instance) {
            revoked += 1;
        }
    }
    Ok(revoked)
}

fn revoke_entry(path: &Path, instance: &str) -> bool {
    path.extension()
        .is_some_and(|extension| extension == PENDING)
        && read_pending(path).is_ok_and(|pending| pending.recipient_instance == instance)
        && fs::remove_file(path).is_ok()
}

fn read_pending(path: &Path) -> Result<Pending> {
    let bytes = crate::fs_util::read_bounded(fs::File::open(path)?, INPUT_LIMIT, "ticket")?;
    Ok(serde_json::from_slice(&bytes)?)
}
