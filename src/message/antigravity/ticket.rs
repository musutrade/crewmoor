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
pub(super) const INJECTED: &str = "injected";
pub(super) const FAILED: &str = "failed";
pub(super) const REFUSED: &str = "refused";
const STAGING: &str = "new";
pub(super) const SOCKET: &str = "sock";
/// Settled ticket records stay inspectable for this long before opportunistic removal.
pub(super) const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) const UNCLAIMED: &str = "Antigravity Hook did not claim the ticket and no native report showed the receiver working; ticket revoked; task not released";
pub(super) const REFUSED_ERROR: &str =
    "Antigravity Hook reported a different instance or conversation; task not released";
pub(super) const REVOKED_DURING_WAIT: &str =
    "Antigravity ticket was revoked before queuing; task not released";
pub(super) const EXPIRED_DURING_WAIT: &str =
    "Antigravity ticket expired before queuing; task not released";
const WRITE_UNCONFIRMED: &str =
    "Antigravity Hook claimed the ticket but its injection response was not confirmed";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    /// Bound sender feedback instance UUID recorded at send time (absent in pre-#135 tickets).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sender_instance: Option<String>,
    /// Canonical binding identifier recorded for receiver-side `(binding_id, message_id)` dedup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) binding_id: Option<String>,
    /// Deterministic SHA-256 digest of business message payload (absent in pre-#155 tickets).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) payload_sha256: Option<String>,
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
        self.path(INJECTED).exists() || self.path(FAILED).exists() || self.path(REFUSED).exists()
    }
    /// Atomically withdraw the pending ticket. `None` proves no Hook can ever release it.
    fn revoke(&self) -> Result<Option<Outcome>> {
        match fs::remove_file(self.path(PENDING)) {
            Ok(()) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.settled(),
            Err(error) => Err(unconfirmed(&format!(
                "Antigravity ticket not revoked ({error})"
            ))),
        }
    }
    /// Inspect post-claim states in transition-safe order so a concurrent `.claimed -> .injected`
    /// or `.claimed -> .failed` rename can never appear as `None`.
    pub(super) fn settled(&self) -> Result<Option<Outcome>> {
        if self.path(CLAIMED).exists() {
            return Err(unconfirmed(WRITE_UNCONFIRMED));
        }
        if self.path(INJECTED).exists() {
            return Ok(Some(Outcome::Injected));
        }
        if self.path(FAILED).exists() {
            return Err(unconfirmed(WRITE_UNCONFIRMED));
        }
        if self.path(REFUSED).exists() {
            return Err(REFUSED_ERROR.into());
        }
        Ok(None)
    }
    /// Trigger failed before request bytes were written or was explicitly refused: nothing may be released later.
    pub(super) fn withdraw(&self, error: Box<dyn std::error::Error>) -> Result<Outcome> {
        match self.revoke()? {
            Some(outcome) => Ok(outcome),
            None if error.is::<NotStarted>() => Err(error),
            None => Err(format!("{error}; Antigravity ticket revoked; task not released").into()),
        }
    }
    /// Trigger outcome is unknown after request bytes were written (or prompt acknowledged):
    /// report any settled Hook state, otherwise keep `.pending` claimable for late delivery.
    pub(super) fn unconfirmed_trigger(
        &self,
        error: &(dyn std::error::Error + 'static),
    ) -> Result<Outcome> {
        if let Some(outcome) = self.settled()? {
            return Ok(outcome);
        }
        Err(unconfirmed(&format!(
            "{error}; Antigravity ticket kept pending for late delivery"
        )))
    }
    /// Post-submit receiver recheck failed: withdraw any unclaimed ticket and never resend.
    pub(super) fn withdraw_recheck(&self, error: Box<dyn std::error::Error>) -> Result<Outcome> {
        match self.revoke()? {
            Some(outcome) => Ok(outcome),
            None => Err(format!(
                "{error}; Antigravity ticket revoked; task not released; do not automatically resend"
            )
            .into()),
        }
    }
    /// The synchronous window is over. A working receiver keeps its queued ticket only when
    /// that pending ticket still exists and has not expired.
    pub(super) fn settle(&self, working: bool) -> Result<Outcome> {
        if let Some(outcome) = self.settled()? {
            return Ok(outcome);
        }
        if working {
            return self.confirm_queued();
        }
        self.revoke()?.ok_or_else(|| UNCLAIMED.into())
    }
    fn confirm_queued(&self) -> Result<Outcome> {
        match read_pending_if_present(&self.path(PENDING)) {
            Ok(Some(pending)) => self.check_live_pending(&pending),
            Ok(None) => self.settled()?.ok_or_else(|| REVOKED_DURING_WAIT.into()),
            Err(error) => Err(unconfirmed(&format!(
                "Antigravity pending ticket unreadable while confirming queue ({error})"
            ))),
        }
    }
    fn check_live_pending(&self, pending: &Pending) -> Result<Outcome> {
        if pending.expires_ms > super::now_ms()? {
            return Ok(Outcome::Queued);
        }
        self.revoke()?.ok_or_else(|| EXPIRED_DURING_WAIT.into())
    }
    /// Hook side: atomically claim or refuse the pending ticket. Only one rename can succeed.
    pub(super) fn finish(&self, kind: &str) -> bool {
        fs::rename(self.path(PENDING), self.path(kind)).is_ok()
    }
    /// Hook side: record whether writing and flushing `injectSteps` succeeded.
    pub(super) fn confirm(&self, kind: &str) -> bool {
        fs::rename(self.path(CLAIMED), self.path(kind)).is_ok()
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
    let bytes = serde_json::to_vec(pending)?;
    if bytes.len() as u64 > INPUT_LIMIT {
        return Err(format!(
            "Antigravity pending ticket exceeds {INPUT_LIMIT} byte limit ({} bytes)",
            bytes.len()
        )
        .into());
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(staging)?;
    file.write_all(&bytes)?;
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

/// Check whether `instance` currently has any unclaimed `.pending` ticket.
/// Corrupt, oversized, unreadable, or non-regular files in shared `agy-tickets/` are skipped
/// with a stderr warning so one bad file cannot break unrelated teams sharing the registry.
pub(crate) fn has_pending_tickets(registry: &Path, instance: &str) -> Result<bool> {
    let entries = match fs::read_dir(registry.join(TICKET_DIRECTORY)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        entries => entries?,
    };
    scan_pending_entries(entries, instance)
}

fn scan_pending_entries(entries: fs::ReadDir, instance: &str) -> Result<bool> {
    for entry in entries {
        let path = entry?.path();
        if let Some(pending) = read_scannable_pending(&path)
            && pending.recipient_instance == instance
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Look up a live (non-expired) unclaimed `.pending` ticket matching
/// `(recipient_instance, binding_id, message_id)`.
pub(crate) fn find_pending_intake(
    registry: &Path,
    recipient_instance: &str,
    binding_id: &str,
    message_id: &str,
) -> Result<Option<(String, Option<String>)>> {
    let entries = match fs::read_dir(registry.join(TICKET_DIRECTORY)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        entries => entries?,
    };
    let now = super::now_ms()?;
    scan_matching_pending(entries, recipient_instance, binding_id, message_id, now)
}

fn scan_matching_pending(
    entries: fs::ReadDir,
    recipient_instance: &str,
    binding_id: &str,
    message_id: &str,
    now: u64,
) -> Result<Option<(String, Option<String>)>> {
    for entry in entries {
        let path = entry?.path();
        if let Some(pending) = read_scannable_pending(&path)
            && pending_matches_intake(&pending, recipient_instance, binding_id, message_id, now)
        {
            return Ok(Some((
                pending.expected_conversation_id,
                pending.payload_sha256,
            )));
        }
    }
    Ok(None)
}

fn pending_matches_intake(
    pending: &Pending,
    recipient_instance: &str,
    binding_id: &str,
    message_id: &str,
    now: u64,
) -> bool {
    pending.recipient_instance == recipient_instance
        && pending.binding_id.as_deref() == Some(binding_id)
        && pending.message_id == message_id
        && pending.expires_ms > now
}

/// Read one `.pending` entry during a shared-directory scan, skipping and logging any corrupt,
/// oversized, unreadable, or non-regular file so unrelated teams remain isolated.
pub(super) fn read_scannable_pending(path: &Path) -> Option<Pending> {
    if !path
        .extension()
        .is_some_and(|extension| extension == PENDING)
    {
        return None;
    }
    match read_checked_pending(path) {
        Ok(pending) => pending,
        Err(error) => {
            eprintln!(
                "crewmoor warning: skipping corrupt or unreadable pending ticket {}: {error}",
                path.display()
            );
            None
        }
    }
}

fn read_checked_pending(path: &Path) -> Result<Option<Pending>> {
    if !pending_is_regular(path)? {
        return Ok(None);
    }
    read_pending_if_present(path)
}

pub(super) fn pending_is_regular(path: &Path) -> Result<bool> {
    match fs::metadata(path) {
        Ok(meta) => require_pending_regular(&meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn require_pending_regular(meta: &fs::Metadata) -> Result<bool> {
    if !meta.is_file() {
        return Err("Antigravity pending ticket is not a regular file".into());
    }
    Ok(true)
}

/// Revoke every unclaimed ticket addressed to `instance`, e.g. when its team stops.
/// Returns how many pending tickets were withdrawn; a claimed ticket is never touched.
/// Unrelated corrupt/unreadable/non-regular `.pending` files are skipped with a stderr warning.
pub fn revoke_instance(registry: &Path, instance: &str) -> Result<usize> {
    let entries = match fs::read_dir(registry.join(TICKET_DIRECTORY)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        entries => entries?,
    };
    let (revoked, failures) = revoke_entries(entries, instance);
    if failures.is_empty() {
        return Ok(revoked);
    }
    Err(format!(
        "Antigravity ticket revocation incomplete (revoked {revoked}): {}",
        failures.join("; ")
    )
    .into())
}

fn revoke_entries(entries: fs::ReadDir, instance: &str) -> (usize, Vec<String>) {
    let mut revoked = 0;
    let mut failures = Vec::new();
    for entry in entries {
        match entry
            .map_err(Into::into)
            .and_then(|entry| revoke_entry(&entry.path(), instance))
        {
            Ok(true) => revoked += 1,
            Ok(false) => {}
            Err(error) => failures.push(error.to_string()),
        }
    }
    (revoked, failures)
}

fn revoke_entry(path: &Path, instance: &str) -> Result<bool> {
    let Some(pending) = read_scannable_pending(path) else {
        return Ok(false);
    };
    if pending.recipient_instance != instance {
        return Ok(false);
    }
    remove_if_present(path)
}

fn read_pending(path: &Path) -> Result<Pending> {
    parse_pending(fs::File::open(path)?)
}

pub(super) fn read_pending_if_present(path: &Path) -> Result<Option<Pending>> {
    match fs::File::open(path) {
        Ok(file) => Ok(Some(parse_pending(file)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn parse_pending(file: fs::File) -> Result<Pending> {
    let bytes = crate::fs_util::read_bounded(file, INPUT_LIMIT, "ticket")?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn remove_if_present(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn unconfirmed(detail: &str) -> Box<dyn std::error::Error> {
    format!("{SUBMISSION_UNCONFIRMED}: {detail}; do not automatically resend").into()
}
