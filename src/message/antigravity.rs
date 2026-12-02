//! The terminal receives a ticket. Only the native PreInvocation Hook can claim its body.
use super::{Binding, Member, NotStarted, SUBMISSION_UNCONFIRMED, Transport};
use crate::{
    Result,
    config::{AgentKind, Runtime},
    feedback,
    native::strings,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const PROMPT_PREFIX: &str = "CM-";
const DIRECTORY_PREFIX: &str = "crewmoor-agy-";
const TOKEN_LENGTH: usize = 32;
const SOCKET_FILE: &str = "delivery.sock";
const HOOK_TIMEOUT: Duration = Duration::from_secs(4);
const INPUT_LIMIT: u64 = 1_048_576;

#[derive(Serialize, Deserialize)]
struct Claim {
    instance: String,
    conversation_id: String,
}

#[derive(Serialize, Deserialize)]
enum Offer {
    Release(String),
    Refuse,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreInvocation {
    hook_event_name: String,
    conversation_id: String,
    last_user_input: Option<String>,
}

pub(super) fn send(
    binding: &Binding,
    recipient: &Member,
    envelope: &str,
    transport: &impl Transport,
) -> Result<()> {
    let deadline = deadline(transport)?;
    let session = recipient
        .native_session
        .as_deref()
        .ok_or("missing bound Antigravity conversation")?;
    // Keep the literal ticket free of agy's y/n tool-confirmation keys.
    let token = uuid::Uuid::new_v4().simple().to_string();
    let directory = tempfile::Builder::new()
        .prefix(&format!("{DIRECTORY_PREFIX}{token}"))
        .rand_bytes(0)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let socket = directory.path().join(SOCKET_FILE);
    let listener = UnixListener::bind(&socket)?;
    let ticket = format!("{PROMPT_PREFIX}{token}");
    std::thread::scope(|scope| {
        // Core can wait for a native state change after pasting, while the Hook is already waiting.
        let handoff = scope.spawn(move || {
            accept(listener, deadline)
                .and_then(|stream| offer(&stream, binding, recipient, session, envelope, deadline))
                .map_err(|error| error.to_string())
        });
        let submitted = trigger(binding, recipient, &ticket, transport);
        if submitted.is_err() {
            // Wake an otherwise empty listener. This connection has no claim and receives nothing.
            let _ = UnixStream::connect(&socket);
        }
        let delivered = handoff
            .join()
            .map_err(|_| "Antigravity delivery thread failed")?;
        delivery_result(submitted, delivered.map_err(Into::into))
    })
}

fn delivery_result(submitted: Result<()>, delivered: Result<()>) -> Result<()> {
    // The Hook can reply before the container returns. Its evidence takes precedence.
    if delivered.is_ok()
        || delivered
            .as_ref()
            .is_err_and(|error| error.to_string().starts_with(SUBMISSION_UNCONFIRMED))
    {
        return delivered;
    }
    submitted.and(delivered)
}

fn deadline(transport: &impl Transport) -> Result<Instant> {
    let remaining = transport.remaining();
    if remaining.is_zero() {
        return Err(NotStarted.into());
    }
    Ok(Instant::now() + remaining)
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
                return Err(
                    "Herdr did not acknowledge the Antigravity ticket; task not released".into(),
                );
            }
            binding.verify(recipient, &reply["agent"])
        }
        Runtime::Core => super::core::antigravity_trigger(binding, recipient, ticket, transport),
    }
}

fn accept(listener: UnixListener, deadline: Instant) -> Result<UnixStream> {
    let timeout = time_left(deadline)?.as_millis().saturating_add(1);
    let millis = i32::try_from(timeout).unwrap_or(i32::MAX);
    let mut descriptor = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: descriptor is a live pollfd and its listener remains open across this call.
    match unsafe { libc::poll(&mut descriptor, 1, millis) } {
        1 => {
            listener.set_nonblocking(true)?;
            Ok(listener.accept()?.0)
        }
        0 => Err("Antigravity Hook did not claim the ticket; task not released".into()),
        _ => Err(io::Error::last_os_error().into()),
    }
}

fn offer(
    stream: &UnixStream,
    binding: &Binding,
    recipient: &Member,
    expected_session: &str,
    envelope: &str,
    deadline: Instant,
) -> Result<()> {
    let claim: Claim = read_frame(stream, 2048, deadline)?;
    if claim.instance != recipient.context.instance || claim.conversation_id != expected_session {
        write_frame(stream, &Offer::Refuse, deadline)?;
        return Err(
            "Antigravity Hook reported a different instance or conversation; task not released"
                .into(),
        );
    }
    binding.guard()?;
    feedback::require_unchanged(&binding.config.feedback_registry, &recipient.context)?;
    release(stream, envelope, deadline).map_err(|error| {
        format!("{SUBMISSION_UNCONFIRMED}: Antigravity Hook receipt missing ({error}); do not automatically resend").into()
    })
}

fn release(mut stream: &UnixStream, envelope: &str, deadline: Instant) -> Result<()> {
    write_frame(stream, &Offer::Release(envelope.into()), deadline)?;
    stream.set_read_timeout(Some(time_left(deadline)?))?;
    let mut receipt = [0_u8];
    stream.read_exact(&mut receipt)?;
    if receipt != [1] {
        return Err("invalid Antigravity Hook receipt".into());
    }
    Ok(())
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
    let Some(stream) = input.last_user_input.as_deref().and_then(claim_ticket) else {
        if feedback::note_antigravity_invocation(registry, context, &input.conversation_id).is_err()
        {
            eprintln!("CrewMoor could not record the Antigravity session observation");
        }
        return reply(output, &json!({}));
    };
    let claim = Claim {
        instance: context.instance.clone(),
        conversation_id: input.conversation_id,
    };
    let deadline = Instant::now() + HOOK_TIMEOUT;
    match collect(&stream, &claim, deadline) {
        Ok(Offer::Release(envelope)) => inject(output, &stream, &envelope, deadline),
        Ok(Offer::Refuse) => reject(
            output,
            "CrewMoor task refused because the Antigravity conversation changed.",
        ),
        Err(_) => reject(
            output,
            "CrewMoor task unavailable. The delivery can no longer be claimed.",
        ),
    }
}

fn invocation(bytes: &[u8]) -> Option<PreInvocation> {
    if bytes.len() as u64 > INPUT_LIMIT {
        return None;
    }
    let input: PreInvocation = serde_json::from_slice(bytes).ok()?;
    (input.hook_event_name == "PreInvocation").then_some(input)
}
fn claim_ticket(prompt: &str) -> Option<UnixStream> {
    let token = prompt.strip_prefix(PROMPT_PREFIX)?;
    let directory = private_ticket(token)?;
    UnixStream::connect(directory.join(SOCKET_FILE)).ok()
}

fn private_ticket(token: &str) -> Option<PathBuf> {
    if token.len() != TOKEN_LENGTH
        || !token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let directory = Path::new("/tmp").join(format!("{DIRECTORY_PREFIX}{token}"));
    let metadata = fs::symlink_metadata(&directory).ok()?;
    // SAFETY: this POSIX getter reads the current effective user ID and has no arguments.
    let local_user = unsafe { libc::geteuid() };
    let private = metadata.is_dir() && metadata.uid() == local_user && metadata.mode() & 0o077 == 0;
    private.then_some(directory)
}

fn collect(stream: &UnixStream, claim: &Claim, deadline: Instant) -> Result<Offer> {
    write_frame(stream, claim, deadline)?;
    read_frame(stream, INPUT_LIMIT, deadline)
}

fn inject(
    output: &mut impl Write,
    stream: &UnixStream,
    envelope: &str,
    deadline: Instant,
) -> Result<()> {
    reply(output, &json!({"injectSteps":[{"userMessage":envelope}]}))?;
    // A lost receipt after stdout was flushed leaves submission unconfirmed at the caller.
    let _ = acknowledge(stream, deadline);
    Ok(())
}

fn acknowledge(mut stream: &UnixStream, deadline: Instant) -> Result<()> {
    stream.set_write_timeout(Some(time_left(deadline)?))?;
    stream.write_all(&[1])?;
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

fn write_frame(mut stream: &UnixStream, value: &impl Serialize, deadline: Instant) -> Result<()> {
    stream.set_write_timeout(Some(time_left(deadline)?))?;
    let mut frame = serde_json::to_vec(value)?;
    frame.push(b'\n');
    stream.write_all(&frame)?;
    Ok(())
}

fn read_frame<T: DeserializeOwned>(
    stream: &UnixStream,
    limit: u64,
    deadline: Instant,
) -> Result<T> {
    stream.set_read_timeout(Some(time_left(deadline)?))?;
    let mut frame = Vec::new();
    BufReader::new(stream)
        .take(limit)
        .read_until(b'\n', &mut frame)?;
    if frame.last() != Some(&b'\n') {
        return Err("incomplete Antigravity Hook frame".into());
    }
    Ok(serde_json::from_slice(&frame)?)
}

fn time_left(deadline: Instant) -> Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("Antigravity Hook delivery timed out".into());
    }
    Ok(remaining)
}
