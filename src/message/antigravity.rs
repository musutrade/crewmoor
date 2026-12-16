//! The terminal receives a ticket. Only the native PreInvocation Hook can claim its body.
//!
//! A ticket is a one-shot `<token>.pending` file under `<feedback_registry>/agy-tickets/`.
//! The Hook claims it at most once with an atomic `rename` to `<token>.claimed`; the sender
//! revokes it with an atomic `remove_file`. Exactly one of the two can win.
use super::{Binding, Member, NotStarted, SUBMISSION_UNCONFIRMED, Transport};
use crate::{
    Result,
    config::{AgentKind, Runtime},
    feedback,
    native::strings,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const PROMPT_PREFIX: &str = "CM-";
const TOKEN_LENGTH: usize = 32;
const INPUT_LIMIT: u64 = 1_048_576;
/// Shared with the PreInvocation Hook through the explicit feedback registry, never `/tmp`.
pub const TICKET_DIRECTORY: &str = "agy-tickets";
const PENDING: &str = "pending";
const CLAIMED: &str = "claimed";
const REFUSED: &str = "refused";
const STAGING: &str = "new";
const SOCKET: &str = "sock";
/// `sockaddr_un.sun_path` holds 108 bytes on Linux, including the terminator.
const SUN_PATH_LIMIT: usize = 100;
/// Settled ticket records stay inspectable for this long before opportunistic removal.
const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
/// Written by the native PreInvocation Hook when a model turn starts.
const INVOCATION_FILE: &str = "agy-invocation.json";
const UNCLAIMED: &str = "Antigravity Hook did not claim the ticket and no native report showed the receiver working; ticket revoked; task not released";
const REFUSED_ERROR: &str =
    "Antigravity Hook reported a different instance or conversation; task not released";

/// Honest result of one Antigravity submission.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The matching Hook claimed the ticket and wrote its injection response.
    Injected,
    /// The receiver was working; the ticket stays claimable until it expires.
    Queued,
}
impl Outcome {
    pub(super) fn transport(&self) -> &'static str {
        match self {
            Self::Injected => "hook-injected",
            Self::Queued => "ticket-queued",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    recipient_instance: String,
    expected_conversation_id: String,
    message_id: String,
    envelope: String,
    created_ms: u64,
    expires_ms: u64,
}
impl Pending {
    fn matches(&self, instance: &str, conversation: &str) -> bool {
        self.recipient_instance == instance && self.expected_conversation_id == conversation
    }
}

/// Latest turn start reported by this instance's own PreInvocation Hook.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation {
    conversation_id: String,
    received_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreInvocation {
    hook_event_name: String,
    conversation_id: String,
    last_user_input: Option<String>,
    parent_conversation_id: Option<String>,
    root_conversation_id: Option<String>,
}
impl PreInvocation {
    fn is_subagent(&self) -> bool {
        let has_parent = self
            .parent_conversation_id
            .as_deref()
            .is_some_and(|id| !id.is_empty());
        let differs_from_root = self
            .root_conversation_id
            .as_deref()
            .is_some_and(|root| !root.is_empty() && root != self.conversation_id);
        has_parent || differs_from_root
    }
}

struct Ticket {
    directory: PathBuf,
    token: String,
}
impl Ticket {
    fn name(&self, kind: &str) -> String {
        format!("{}.{kind}", self.token)
    }
    fn path(&self, kind: &str) -> PathBuf {
        self.directory.join(self.name(kind))
    }
    fn prompt(&self) -> String {
        format!("{PROMPT_PREFIX}{}", self.token)
    }
    fn publish(&self, pending: &Pending) -> Result<()> {
        let staging = self.path(STAGING);
        let result = write_staging(&staging, pending)
            .and_then(|()| Ok(fs::rename(&staging, self.path(PENDING))?));
        if result.is_err() {
            let _ = fs::remove_file(&staging);
        }
        result
    }
    fn is_settled(&self) -> bool {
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
    fn withdraw(&self, error: Box<dyn std::error::Error>) -> Result<Outcome> {
        match self.revoke()? {
            Some(outcome) => Ok(outcome),
            None if error.is::<NotStarted>() => Err(error),
            None => Err(format!("{error}; Antigravity ticket revoked; task not released").into()),
        }
    }
    /// The synchronous window is over. A working receiver keeps its queued ticket.
    fn settle(&self, working: bool) -> Result<Outcome> {
        if let Some(outcome) = self.settled()? {
            return Ok(outcome);
        }
        if working {
            return Ok(Outcome::Queued);
        }
        self.revoke()?.ok_or_else(|| UNCLAIMED.into())
    }
    /// Hook side: move the pending ticket to its final state. Only one rename can succeed.
    fn finish(&self, kind: &str) -> bool {
        fs::rename(self.path(PENDING), self.path(kind)).is_ok()
    }
    fn read(&self) -> Result<Pending> {
        read_pending(&self.path(PENDING))
    }
    fn wake(&self) {
        let Ok(handle) = fs::File::open(&self.directory) else {
            return;
        };
        // The sender may already have returned. Its ticket state is on disk either way.
        let _ = UnixStream::connect(address(&self.directory, &handle, &self.name(SOCKET)));
    }
}

/// Short-lived wake socket; the Hook connects after it settled the ticket.
struct Wake {
    listener: UnixListener,
    path: PathBuf,
}
impl Wake {
    fn bind(ticket: &Ticket) -> Result<Self> {
        let handle = fs::File::open(&ticket.directory)?;
        let name = ticket.name(SOCKET);
        let listener = UnixListener::bind(address(&ticket.directory, &handle, &name))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path: ticket.path(SOCKET),
        })
    }
    fn wait(&self, ticket: &Ticket, window: Duration) -> Result<()> {
        let end = Instant::now() + window;
        while !ticket.is_settled() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            self.poll(left)?;
        }
        Ok(())
    }
    fn poll(&self, left: Duration) -> Result<()> {
        let millis = i32::try_from(left.as_millis().saturating_add(1)).unwrap_or(i32::MAX);
        let mut descriptor = libc::pollfd {
            fd: self.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: descriptor is a live pollfd and its listener remains open across this call.
        if unsafe { libc::poll(&mut descriptor, 1, millis) } < 0 {
            let error = io::Error::last_os_error();
            return interrupted(error);
        }
        // Any connection is only a hint; the ticket files decide the outcome.
        let _ = self.listener.accept();
        Ok(())
    }
}
impl Drop for Wake {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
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
fn interrupted(error: io::Error) -> Result<()> {
    if error.kind() == io::ErrorKind::Interrupted {
        return Ok(());
    }
    Err(error.into())
}

/// A deep registry keeps a short socket address through the open directory descriptor.
fn address(directory: &Path, handle: &fs::File, name: &str) -> PathBuf {
    let direct = directory.join(name);
    if direct.as_os_str().len() < SUN_PATH_LIMIT {
        return direct;
    }
    Path::new("/proc/self/fd")
        .join(handle.as_raw_fd().to_string())
        .join(name)
}

pub(super) fn send(
    binding: &Binding,
    recipient: &Member,
    message_id: &str,
    envelope: &str,
    transport: &impl Transport,
) -> Result<Outcome> {
    if transport.remaining().is_zero() {
        return Err(NotStarted.into());
    }
    let session = recipient
        .native_session
        .as_deref()
        .ok_or("missing bound Antigravity conversation")?;
    let directory = ticket_directory(&binding.config.feedback_registry)?;
    sweep(&directory);
    let working = receiver_working(binding, recipient, transport)?;
    // Keep the literal ticket free of agy's y/n tool-confirmation keys.
    let ticket = Ticket {
        directory,
        token: uuid::Uuid::new_v4().simple().to_string(),
    };
    let wake = Wake::bind(&ticket)?;
    let created_ms = now_ms()?;
    ticket.publish(&Pending {
        recipient_instance: recipient.context.instance.clone(),
        expected_conversation_id: session.into(),
        message_id: message_id.into(),
        envelope: envelope.into(),
        created_ms,
        expires_ms: expiry(created_ms, transport.ticket_ttl()),
    })?;
    submit(binding, recipient, &ticket, &wake, working, transport)
}

fn expiry(created_ms: u64, lifetime: Duration) -> u64 {
    let lifetime = u64::try_from(lifetime.as_millis()).unwrap_or(u64::MAX);
    created_ms.saturating_add(lifetime)
}

fn submit(
    binding: &Binding,
    recipient: &Member,
    ticket: &Ticket,
    wake: &Wake,
    working: bool,
    transport: &impl Transport,
) -> Result<Outcome> {
    if let Err(error) = trigger(binding, recipient, &ticket.prompt(), transport) {
        return ticket.withdraw(error);
    }
    // The window starts after submission; route checks never shorten it.
    if let Err(error) = wake.wait(ticket, transport.claim_window()) {
        return ticket.withdraw(error);
    }
    let current = if ticket.is_settled() {
        working
    } else {
        receiver_working(binding, recipient, transport).unwrap_or(working)
    };
    ticket.settle(current)
}

/// Only a native report of `working` may keep an unclaimed ticket; anything else is unknown.
fn receiver_working(
    binding: &Binding,
    recipient: &Member,
    transport: &impl Transport,
) -> Result<bool> {
    let value = super::binding::get(&binding.config, &recipient.handle, transport)?;
    binding.verify(recipient, &value)?;
    Ok(match binding.config.runtime {
        Runtime::Tui => tui_working(&binding.config.feedback_registry, recipient, &value),
        // hc 0.1.17 `terminal.get`: a native OSC 7501 report in status.state.
        Runtime::Core => value["reported"] == true && value["status"]["state"] == "working",
    })
}

fn tui_working(registry: &Path, recipient: &Member, agent: &Value) -> bool {
    // Herdr 0.9.5 AgentInfo: agent_status is a native report only with full hook authority.
    // Its Antigravity integration reports no state, so this is otherwise screen detection.
    if agent["screen_detection_skipped"] == true {
        return agent["agent_status"] == "working";
    }
    recipient
        .native_session
        .as_deref()
        .is_some_and(|session| hook_working(registry, &recipient.context.instance, session))
}

/// CrewMoor's own Antigravity Hooks: a PreInvocation newer than the last Stop of the bound
/// conversation means a turn is running. Missing or unreadable facts are unknown.
fn hook_working(registry: &Path, instance: &str, session: &str) -> bool {
    let Ok(invocation) = last_invocation(registry, instance) else {
        return false;
    };
    let stopped = feedback::journal::latest_idle_stop(registry, instance, session);
    invocation.conversation_id == session
        && stopped.is_ok_and(|stop| stop.is_none_or(|stop| invocation.received_ms > stop))
}

fn last_invocation(registry: &Path, instance: &str) -> Result<Invocation> {
    let path = feedback::model::instance_dir(registry, instance)?.join(INVOCATION_FILE);
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Atomically replace the instance's turn-start fact.
fn note_invocation(registry: &Path, instance: &str, conversation: &str) -> Result<()> {
    let root = feedback::model::instance_dir(registry, instance)?;
    let mut file = tempfile::NamedTempFile::new_in(&root)?;
    let invocation = Invocation {
        conversation_id: conversation.into(),
        received_ms: now_ms()?,
    };
    serde_json::to_writer(&mut file, &invocation)?;
    file.persist(root.join(INVOCATION_FILE))?;
    Ok(())
}

/// The model turn proceeds: record its start before answering the Hook.
fn turn_starts(registry: &Path, context: &feedback::Context, conversation: &str) {
    if let Err(error) = note_invocation(registry, &context.instance, conversation) {
        eprintln!("CrewMoor could not record the Antigravity turn start: {error}");
    }
}

fn trigger(
    binding: &Binding,
    recipient: &Member,
    ticket: &str,
    transport: &impl Transport,
) -> Result<()> {
    match binding.config.runtime {
        Runtime::Tui => {
            let reply = transport.call(
                &binding.config,
                &strings(&["agent", "prompt", &recipient.handle, ticket]),
            )?;
            if reply["type"] != "agent_prompted" {
                return Err("Herdr did not acknowledge the Antigravity ticket".into());
            }
            binding.verify(recipient, &reply["agent"])
        }
        Runtime::Core => super::core::antigravity_trigger(binding, recipient, ticket, transport),
    }
}

fn ticket_directory(registry: &Path) -> Result<PathBuf> {
    let directory = registry.join(TICKET_DIRECTORY);
    if let Err(error) = fs::DirBuilder::new().mode(0o700).create(&directory)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error.into());
    }
    private(&directory)?;
    Ok(directory)
}

fn private(directory: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(directory)?;
    // SAFETY: this POSIX getter reads the current effective user ID and has no arguments.
    let local_user = unsafe { libc::geteuid() };
    if !metadata.is_dir() || metadata.uid() != local_user || metadata.mode() & 0o077 != 0 {
        return Err("Antigravity ticket directory is not private".into());
    }
    Ok(())
}

/// Opportunistic removal of long-settled or abandoned ticket files.
fn sweep(directory: &Path) {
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
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(INPUT_LIMIT)
        .read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn now_ms() -> Result<u64> {
    feedback::journal::now()
}

pub(crate) fn hook(registry: &Path) -> Result<()> {
    let mut output = io::stdout().lock();
    let Some(instance) = std::env::var_os(feedback::INSTANCE_ENV) else {
        return reply(&mut output, &json!({}));
    };
    let instance = instance.to_string_lossy();
    let Ok(context) = feedback::model::load_for_agent(registry, &instance, &AgentKind::Antigravity)
    else {
        return reply(&mut output, &json!({}));
    };
    let mut bytes = Vec::new();
    io::stdin().take(INPUT_LIMIT + 1).read_to_end(&mut bytes)?;
    let Some(input) = invocation(&bytes) else {
        return reply(&mut output, &json!({}));
    };
    handle_hook(registry, &context, input, &mut output)
}

fn handle_hook(
    registry: &Path,
    context: &feedback::Context,
    input: PreInvocation,
    output: &mut impl Write,
) -> Result<()> {
    let Some(tokens) = input.last_user_input.as_deref().and_then(ticket_batch) else {
        observe_root_invocation(registry, context, &input);
        return reply(output, &json!({}));
    };
    // A pure ticket batch never reaches the model as text.
    let tickets = open_batch(registry, tokens);
    let refused = tickets
        .iter()
        .any(|(_, pending)| !pending.matches(&context.instance, &input.conversation_id))
        || feedback::require_unchanged(registry, context).is_err();
    if refused {
        settle_all(&tickets, REFUSED);
        return reject(
            output,
            "CrewMoor task refused because the Antigravity conversation changed.",
        );
    }
    let claimed: Vec<_> = tickets
        .into_iter()
        .filter(|(ticket, _)| ticket.finish(CLAIMED))
        .collect();
    // A terminated invocation runs no turn, so only an injection is a turn start.
    if !claimed.is_empty() {
        turn_starts(registry, context, &input.conversation_id);
    }
    inject(output, &claimed)
}

fn observe_root_invocation(registry: &Path, context: &feedback::Context, input: &PreInvocation) {
    if input.is_subagent() {
        return;
    }
    if let Err(error) =
        feedback::note_antigravity_invocation(registry, context, &input.conversation_id)
    {
        eprintln!("CrewMoor could not record the Antigravity session observation: {error}");
    }
    turn_starts(registry, context, &input.conversation_id);
}

fn open_batch(registry: &Path, tokens: Vec<String>) -> Vec<(Ticket, Pending)> {
    let directory = registry.join(TICKET_DIRECTORY);
    if private(&directory).is_err() {
        return Vec::new();
    }
    let now = now_ms().unwrap_or(u64::MAX);
    tokens
        .into_iter()
        .filter_map(|token| {
            let ticket = Ticket {
                directory: directory.clone(),
                token,
            };
            let pending = ticket.read().ok()?;
            live(ticket, pending, now)
        })
        .collect()
}

fn live(ticket: Ticket, pending: Pending, now: u64) -> Option<(Ticket, Pending)> {
    if pending.expires_ms <= now {
        // Expired: it can never be released, so remove it on the way.
        let _ = fs::remove_file(ticket.path(PENDING));
        return None;
    }
    Some((ticket, pending))
}

fn settle_all(tickets: &[(Ticket, Pending)], kind: &str) {
    for (ticket, _) in tickets {
        if ticket.finish(kind) {
            ticket.wake();
        }
    }
}

/// `Some` only when every non-empty line is exactly one CrewMoor ticket.
fn ticket_batch(prompt: &str) -> Option<Vec<String>> {
    let tokens: Option<Vec<String>> = prompt
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ticket_token)
        .collect();
    tokens.filter(|tokens| !tokens.is_empty())
}

fn ticket_token(line: &str) -> Option<String> {
    let token = line.strip_prefix(PROMPT_PREFIX)?;
    let valid = token.len() == TOKEN_LENGTH
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    valid.then(|| token.to_owned())
}

fn invocation(bytes: &[u8]) -> Option<PreInvocation> {
    if bytes.len() as u64 > INPUT_LIMIT {
        return None;
    }
    let input: PreInvocation = serde_json::from_slice(bytes).ok()?;
    (input.hook_event_name == "PreInvocation").then_some(input)
}

fn inject(output: &mut impl Write, claimed: &[(Ticket, Pending)]) -> Result<()> {
    if claimed.is_empty() {
        return reject(
            output,
            "CrewMoor task unavailable. The delivery can no longer be claimed.",
        );
    }
    let steps: Vec<Value> = claimed
        .iter()
        .map(|(_, pending)| json!({"userMessage":pending.envelope}))
        .collect();
    reply(output, &json!({"injectSteps":steps}))?;
    for (ticket, _) in claimed {
        ticket.wake();
    }
    Ok(())
}

fn reject(output: &mut impl Write, reason: &str) -> Result<()> {
    reply(
        output,
        &json!({"terminationBehavior":"terminate","injectSteps":[{"errorMessage":{"userMessage":reason}}]}),
    )
}

fn reply(output: &mut impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *output, value)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(instance: &str, expires_ms: u64) -> Pending {
        Pending {
            recipient_instance: instance.into(),
            expected_conversation_id: "conversation".into(),
            message_id: "m1".into(),
            envelope: "{}".into(),
            created_ms: 1,
            expires_ms,
        }
    }

    fn ticket(directory: &Path, token: &str) -> Ticket {
        Ticket {
            directory: directory.into(),
            token: token.into(),
        }
    }

    #[test]
    fn deep_registry_keeps_a_short_socket_address() {
        let root = tempfile::tempdir().unwrap();
        let deep = root.path().join("d".repeat(120));
        fs::create_dir(&deep).unwrap();
        let directory = ticket_directory(&deep).unwrap();
        let ticket = ticket(&directory, &"a".repeat(TOKEN_LENGTH));
        let wake = Wake::bind(&ticket).unwrap();
        assert!(ticket.path(SOCKET).exists());
        ticket.wake();
        wake.poll(Duration::from_secs(5)).unwrap();
        drop(wake);
        assert!(!ticket.path(SOCKET).exists());
    }

    #[test]
    fn ticket_directory_refuses_a_shared_location() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(TICKET_DIRECTORY);
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        let error = ticket_directory(root.path()).unwrap_err().to_string();
        assert!(error.contains("not private"));
        let file = root.path().join("file");
        fs::write(&file, b"").unwrap();
        assert!(ticket_directory(&file).is_err());
    }

    #[test]
    fn revoke_instance_removes_only_that_instance_pending_tickets() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(revoke_instance(root.path(), "a").unwrap(), 0);
        let directory = ticket_directory(root.path()).unwrap();
        let first = ticket(&directory, &"1".repeat(TOKEN_LENGTH));
        let other = ticket(&directory, &"2".repeat(TOKEN_LENGTH));
        let claimed = ticket(&directory, &"3".repeat(TOKEN_LENGTH));
        first.publish(&pending("a", u64::MAX)).unwrap();
        other.publish(&pending("b", u64::MAX)).unwrap();
        claimed.publish(&pending("a", u64::MAX)).unwrap();
        assert!(claimed.finish(CLAIMED));
        fs::write(directory.join("junk.pending"), b"not json").unwrap();
        assert_eq!(revoke_instance(root.path(), "a").unwrap(), 1);
        assert!(!first.path(PENDING).exists());
        assert!(other.path(PENDING).exists());
        assert!(claimed.path(CLAIMED).exists());
        assert_eq!(first.settle(false).unwrap_err().to_string(), UNCLAIMED);
    }

    #[test]
    fn settlement_prefers_the_hook_evidence() {
        let root = tempfile::tempdir().unwrap();
        let directory = ticket_directory(root.path()).unwrap();
        let claimed = ticket(&directory, &"4".repeat(TOKEN_LENGTH));
        claimed.publish(&pending("a", u64::MAX)).unwrap();
        assert!(claimed.finish(CLAIMED));
        assert_eq!(claimed.settle(false).unwrap(), Outcome::Injected);
        assert_eq!(
            claimed.withdraw("synthetic".into()).unwrap(),
            Outcome::Injected
        );
        let refused = ticket(&directory, &"5".repeat(TOKEN_LENGTH));
        refused.publish(&pending("a", u64::MAX)).unwrap();
        assert!(refused.finish(REFUSED));
        assert_eq!(refused.settle(true).unwrap_err().to_string(), REFUSED_ERROR);
        let queued = ticket(&directory, &"6".repeat(TOKEN_LENGTH));
        queued.publish(&pending("a", u64::MAX)).unwrap();
        assert_eq!(queued.settle(true).unwrap(), Outcome::Queued);
        assert!(queued.path(PENDING).exists());
        let error = queued.withdraw(NotStarted.into()).unwrap_err();
        assert!(error.is::<NotStarted>());
        assert!(!queued.path(PENDING).exists());
    }

    #[test]
    fn sweep_removes_only_files_past_retention() {
        let root = tempfile::tempdir().unwrap();
        let directory = ticket_directory(root.path()).unwrap();
        let old = directory.join("old.claimed");
        let fresh = directory.join("fresh.claimed");
        fs::write(&old, b"").unwrap();
        fs::write(&fresh, b"").unwrap();
        let past = SystemTime::now() - RETENTION - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(past)
            .unwrap();
        sweep(&directory);
        assert!(!old.exists());
        assert!(fresh.exists());
    }

    #[test]
    fn batch_parsing_accepts_only_pure_ticket_lines() {
        let a = format!("CM-{}", "a".repeat(TOKEN_LENGTH));
        let b = format!("CM-{}", "b".repeat(TOKEN_LENGTH));
        assert_eq!(
            ticket_batch(&format!(" {a}\n\n{b} \n")).unwrap(),
            ["a".repeat(TOKEN_LENGTH), "b".repeat(TOKEN_LENGTH)]
        );
        assert!(ticket_batch(&format!("{a}\nplease")).is_none());
        assert!(ticket_batch("CM-ABCDEF").is_none());
        assert!(ticket_batch(&format!("CM-{}", "A".repeat(TOKEN_LENGTH))).is_none());
        assert!(ticket_batch(" \n ").is_none());
        assert!(interrupted(io::Error::from(io::ErrorKind::Interrupted)).is_ok());
        assert!(interrupted(io::Error::from(io::ErrorKind::Other)).is_err());
    }
}
