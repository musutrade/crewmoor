//! Existing App core: official plain JSON-RPC, never CLI autostart.
use crate::{Result, config::Runtime, native::strings, process, record::Record};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub session: String,
    pub socket: PathBuf,
    pub core_id: String,
    pub machine: String,
    pub space_id: Option<String>,
    pub tab_id: Option<String>,
}
impl Binding {
    pub fn load(path: &std::path::Path, runtime: &Runtime) -> Result<Self> {
        crate::config::absolute(path)?;
        let binding: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        binding.validate(runtime)?;
        Ok(binding)
    }
    pub fn validate(&self, runtime: &Runtime) -> Result<()> {
        if *runtime != Runtime::Core {
            return Err("App binding requires core".into());
        }
        crate::config::name(&self.session)?;
        component(&self.core_id)?;
        component(&self.machine)?;
        crate::config::absolute(&self.socket)?;
        check_env_program()?;
        self.validate_ids()?;
        Ok(())
    }
    fn validate_ids(&self) -> Result<()> {
        match (&self.space_id, &self.tab_id) {
            (None, None) => Ok(()),
            (Some(_), Some(_)) => self.local_ids().map(|_| ()),
            _ => Err("provide both space_id and tab_id, or omit both for project placement".into()),
        }
    }
    pub fn local_ids(&self) -> Result<(&str, &str)> {
        let space = self
            .space_id
            .as_deref()
            .ok_or("project space not resolved")?;
        let tab = self.tab_id.as_deref().ok_or("project tab not resolved")?;
        Ok((
            local_id(&self.machine, space)?,
            local_id(&self.machine, tab)?,
        ))
    }
}
pub(crate) fn component(value: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err("invalid App machine/local identity".into());
    }
    Ok(())
}
fn local_part<'a>(machine: &str, value: &'a str) -> &'a str {
    value.strip_prefix(&format!("{machine}/")).unwrap_or(value)
}
pub fn local_id<'a>(machine: &str, value: &'a str) -> Result<&'a str> {
    let local = local_part(machine, value);
    component(local)?;
    Ok(local)
}
pub fn connect(r: &Record) -> Result<process::Identity> {
    let value = call(r, &strings(&["server", "status"]))?;
    let app = r.config.core_app().ok_or("missing App binding")?;
    if value["core"]["id"].as_str() != Some(&app.core_id) {
        return Err("configured App core identity differs".into());
    }
    crate::native::identity_from(&value)
}
pub fn call(r: &Record, args: &[String]) -> Result<Value> {
    let (method, params) = request(r, args)?;
    exchange(&r.socket(), method, params)
}
pub fn request(r: &Record, args: &[String]) -> Result<(&'static str, Value)> {
    match args {
        [server, status] if server == "server" && status == "status" => {
            Ok(("server.status", json!({})))
        }
        [document] if document == "app-document" => Ok(("doc.get", json!({"name":"herdr-app"}))),
        [action, terminal] => terminal_request(action, terminal),
        [action, ..] if action == "run" => Ok(("terminal.run", run_params(r)?)),
        _ => Err("App mode forbids service/layout operations".into()),
    }
}
fn terminal_request(action: &str, terminal: &str) -> Result<(&'static str, Value)> {
    let method = match action {
        "get" => "terminal.get",
        "kill" => "terminal.kill",
        "rm" => "terminal.rm",
        _ => return Err("App mode forbids service/layout operations".into()),
    };
    if terminal.contains('/') {
        return Err("App operation must address the local owned terminal".into());
    }
    Ok((method, json!({"terminal":terminal})))
}
fn run_params(r: &Record) -> Result<Value> {
    let app = r.config.core_app().ok_or("missing App binding")?;
    let (space, tab) = app.local_ids()?;
    let mut labels = json!({"crewmoor-owner":r.owner,"crewmoor-team":r.config.team,
        "crewmoor-role":r.config.role,"herdr.space":space,"herdr.tab":tab});
    if let Some(project) = r.core_project() {
        labels["crewmoor-project"] = json!(project.id);
    }
    let mut env = json!({});
    if let Some(instance) = &r.config.feedback_instance {
        env[crate::feedback::INSTANCE_ENV] = json!(instance);
    }
    Ok(
        json!({"argv":crate::core::launch_argv(r),"cwd":r.config.cwd,"name":r.config.scoped_name(),
        "keep":true,"no_parent":true,"no_notify":true,"wait":false,"env":env,
        "labels":labels}),
    )
}
/// The App layout document from the target's socket, read-only (`doc.get`).
pub fn layout(app: &Binding) -> Result<Value> {
    exchange(&app.socket, "doc.get", json!({"name":"herdr-app"}))
}
pub fn exchange(socket: &std::path::Path, method: &str, params: Value) -> Result<Value> {
    exchange_within(socket, method, params, Duration::from_secs(10))
}
/// Failure after one or more request bytes were written to the core socket,
/// so the core may still queue or execute the request.
#[derive(Debug)]
pub struct PostWriteError {
    source: Box<dyn std::error::Error>,
}
impl PostWriteError {
    pub fn new(source: Box<dyn std::error::Error>) -> Self {
        Self { source }
    }
}
impl std::fmt::Display for PostWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.source, f)
    }
}
impl std::error::Error for PostWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}
#[derive(Clone, Copy)]
struct RpcBudget<'a> {
    method: &'a str,
    limit: Duration,
    deadline: Option<Instant>,
}
impl<'a> RpcBudget<'a> {
    fn start(method: &'a str, limit: Duration) -> Self {
        Self {
            method,
            limit,
            deadline: Instant::now().checked_add(limit),
        }
    }
    fn remaining(&self) -> Result<Option<Duration>> {
        let Some(deadline) = self.deadline else {
            return Ok(None);
        };
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| rpc_timeout_error(self.method, self.limit))?;
        Ok(Some(left))
    }
    fn read_timeout(&self) -> io::Error {
        rpc_timeout_error(self.method, self.limit)
    }
}
fn rpc_timeout_error(method: &str, limit: Duration) -> io::Error {
    let budget = format_duration(limit);
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("core RPC {method} timed out after {budget} waiting for response"),
    )
}
fn format_duration(limit: Duration) -> String {
    if limit.subsec_nanos() == 0 {
        return format!("{}s", limit.as_secs());
    }
    format!("{}ms", limit.as_millis())
}
pub fn exchange_within(
    socket: &std::path::Path,
    method: &str,
    params: Value,
    limit: Duration,
) -> Result<Value> {
    let budget = RpcBudget::start(method, limit);
    let mut stream = connect_stream(socket, budget)?;
    let request = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    write_request(&mut stream, format!("{request}\n").as_bytes())?;
    read_reply(&mut stream, budget)
}
fn connect_stream(socket: &std::path::Path, budget: RpcBudget<'_>) -> Result<UnixStream> {
    let first = budget.remaining()?;
    let stream = UnixStream::connect(socket)?;
    stream.set_write_timeout(first)?;
    Ok(stream)
}
fn write_request(stream: &mut impl Write, mut bytes: &[u8]) -> Result<()> {
    let mut wrote = 0usize;
    while !bytes.is_empty() {
        let count = write_step(stream, bytes, wrote)?;
        wrote += count;
        bytes = &bytes[count..];
    }
    Ok(())
}
fn write_step(stream: &mut impl Write, bytes: &[u8], wrote: usize) -> Result<usize> {
    match stream.write(bytes) {
        Ok(0) => Err(write_error(
            io::Error::new(io::ErrorKind::WriteZero, "failed to write core RPC request"),
            wrote,
        )),
        Ok(count) => Ok(count),
        Err(error) => write_io_error(error, wrote),
    }
}
fn write_io_error(error: io::Error, wrote: usize) -> Result<usize> {
    if error.kind() == io::ErrorKind::Interrupted {
        return Ok(0);
    }
    Err(write_error(error, wrote))
}
fn write_error(error: io::Error, wrote: usize) -> Box<dyn std::error::Error> {
    if wrote == 0 {
        error.into()
    } else {
        post_write(error.into())
    }
}
fn read_reply(stream: &mut UnixStream, budget: RpcBudget<'_>) -> Result<Value> {
    let line = read_line_until(stream, budget).map_err(post_write)?;
    let reply = serde_json::from_slice(&line).map_err(|error| post_write(error.into()))?;
    decode_reply(reply)
}
fn decode_reply(reply: Value) -> Result<Value> {
    match decode(reply) {
        Ok(value) => Ok(value),
        Err(error) => {
            if error.is::<crate::failure::NativeFailure>() {
                Err(error)
            } else {
                Err(post_write(error))
            }
        }
    }
}
fn post_write(error: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
    Box::new(PostWriteError::new(error))
}
trait TimedRead {
    fn set_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()>;
    fn read_bytes(&mut self, buf: &mut [u8]) -> io::Result<usize>;
}
impl TimedRead for UnixStream {
    fn set_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.set_read_timeout(timeout)
    }
    fn read_bytes(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read(buf)
    }
}
enum ReadStep {
    Eof,
    Interrupted,
    Bytes(usize),
}
fn read_line_until(stream: &mut impl TimedRead, budget: RpcBudget<'_>) -> Result<Vec<u8>> {
    const LIMIT: usize = 1_048_576;
    let mut line = Vec::new();
    let mut chunk = [0u8; 16_384];
    loop {
        if read_line_step(stream, &mut line, &mut chunk, budget, LIMIT)? {
            return Ok(line);
        }
    }
}
fn read_line_step(
    stream: &mut impl TimedRead,
    line: &mut Vec<u8>,
    chunk: &mut [u8],
    budget: RpcBudget<'_>,
    limit: usize,
) -> Result<bool> {
    stream.set_timeout(budget.remaining()?)?;
    let step = read_chunk(stream, chunk, budget)?;
    apply_read_step(step, line, chunk, limit)
}
fn apply_read_step(step: ReadStep, line: &mut Vec<u8>, chunk: &[u8], limit: usize) -> Result<bool> {
    match step {
        ReadStep::Eof => Ok(true),
        ReadStep::Interrupted => Ok(false),
        ReadStep::Bytes(read) => append_chunk(line, &chunk[..read], limit),
    }
}
fn read_chunk(
    stream: &mut impl TimedRead,
    chunk: &mut [u8],
    budget: RpcBudget<'_>,
) -> Result<ReadStep> {
    match stream.read_bytes(chunk) {
        Ok(0) => Ok(ReadStep::Eof),
        Ok(count) => Ok(ReadStep::Bytes(count)),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(ReadStep::Interrupted),
        Err(error) => Err(map_read_error(error, budget).into()),
    }
}
fn map_read_error(error: io::Error, budget: RpcBudget<'_>) -> io::Error {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        return budget.read_timeout();
    }
    error
}
fn append_chunk(line: &mut Vec<u8>, bytes: &[u8], limit: usize) -> Result<bool> {
    if let Some(end) = bytes.iter().position(|&byte| byte == b'\n') {
        if line.len() + end + 1 > limit {
            return Err("core RPC response exceeds 1 MiB".into());
        }
        line.extend_from_slice(&bytes[..=end]);
        return Ok(true);
    }
    if line.len() + bytes.len() >= limit {
        return Err("core RPC response exceeds 1 MiB".into());
    }
    line.extend_from_slice(bytes);
    Ok(false)
}
pub fn decode(reply: Value) -> Result<Value> {
    if !valid_envelope(&reply) {
        return Err("invalid core RPC envelope".into());
    }
    match (reply.get("result"), reply.get("error")) {
        (Some(result), None) => Ok(result.clone()),
        (None, Some(error)) => Err(decode_error(error)),
        (None, None) => Err("missing core RPC result".into()),
        (Some(_), Some(_)) => Err("invalid core RPC envelope".into()),
    }
}
fn valid_envelope(reply: &Value) -> bool {
    reply["jsonrpc"] == "2.0" && reply["id"] == 1
}
fn decode_error(error: &Value) -> Box<dyn std::error::Error> {
    let Some(native) = parse_native_error(error) else {
        return "invalid core RPC envelope".into();
    };
    Box::new(native)
}
fn parse_native_error(error: &Value) -> Option<crate::failure::NativeFailure> {
    let object = error.as_object()?;
    if !object.get("code").is_some_and(Value::is_i64) {
        return None;
    }
    let message = object.get("message").and_then(Value::as_str)?;
    let code = object
        .get("data")
        .and_then(|data| data.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    Some(crate::failure::NativeFailure {
        code: code.into(),
        message: message.into(),
    })
}
/// Strip inherited launcher context in the new child, never alter the existing core.
/// Native core terminal/session routing, authentication, tools and proxies are retained.
pub const CHILD_MARKERS: &[&str] = &[
    "TOOL_RULE_HOOK_RULES",
    "TOOL_RULE_HOOK_CONTEXT",
    "TOOL_RULE_HOOK_VERIFY",
    "HERDR_SOCKET_PATH",
    "HERDR_SESSION",
    "HERDR_CONFIG_PATH",
    "HERDR_PANE_ID",
    "HERDR_TAB_ID",
    "HERDR_WORKSPACE_ID",
    "HERDR_ENV",
    "OSC7577_TOKEN",
    crate::feedback::INSTANCE_ENV,
    "ANTIGRAVITY_AGENT",
    "ANTIGRAVITY_AGENTAPI_EXE",
    "ANTIGRAVITY_CONVERSATION_ID",
    "ANTIGRAVITY_CSRF_TOKEN",
    "ANTIGRAVITY_LS_ADDRESS",
    "ANTIGRAVITY_LS_VERSION",
    "ANTIGRAVITY_PROJECT_ID",
    "ANTIGRAVITY_ROOT_CONVERSATION_ID",
    "ANTIGRAVITY_SOURCE_METADATA",
    "ANTIGRAVITY_TRAJECTORY_ID",
    crate::config::ANTIGRAVITY_AUTO_COMPACT_OVERRIDE_ENV,
    "CODEX_THREAD_ID",
    "CODEX_SESSION_ID",
    "CODEX_TOOL_CALL_ID",
    "CODEX_CI",
    "CODEX_VERSION",
    "CODEX_INTERNAL_ORIGINATOR_OVERRIDE",
    "CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS",
    "CODEX_SANDBOX",
    "CODEX_SANDBOX_NETWORK_DISABLED",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    crate::opencode::prepare::LAUNCH_ENV,
    "CI",
    "CONTINUOUS_INTEGRATION",
    "NO_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "FORCE_COLOR",
];
pub const ENV_PROGRAM: &str = "/usr/bin/env";
pub(crate) fn check_env_program() -> Result<()> {
    if !crate::fs_util::is_executable(std::path::Path::new(ENV_PROGRAM)) {
        return Err("App child environment executable unavailable".into());
    }
    Ok(())
}
/// core 0.1.17 env is a string overlay, so remove keys with env's direct exec argv.
pub fn child_argv(config: &crate::config::Config) -> Vec<String> {
    let mut argv = child_prefix(config.feedback_instance.is_some());
    if let Some(guard) = &config.tool_guard {
        argv.extend(
            guard
                .environment()
                .into_iter()
                .map(|(key, value)| format!("{key}={value}")),
        );
    }
    if let Some(value) = &config.auto_compact_override {
        argv.push(format!(
            "{}={value}",
            crate::config::ANTIGRAVITY_AUTO_COMPACT_OVERRIDE_ENV
        ));
    }
    argv.extend(config.argv());
    argv
}
/// Only this fixed prefix is recognized when binding the resulting core terminal.
pub fn child_prefix(feedback: bool) -> Vec<String> {
    let mut argv = vec![ENV_PROGRAM.into()];
    for key in CHILD_MARKERS {
        if *key != crate::feedback::INSTANCE_ENV || !feedback {
            argv.extend(["-u".into(), (*key).into()]);
        }
    }
    argv.push("--".into());
    argv
}
pub fn check_host(r: &Record, status: &Value) -> Result<()> {
    let Some(app) = r.config.core_app() else {
        return Ok(());
    };
    if status["core"]["id"].as_str() != Some(&app.core_id) {
        return Err("App core changed".into());
    }
    let server = r.server.as_ref().ok_or("missing external server")?;
    check_host_processes(server, status)
}
/// Reuse the launch host guard for read-only generation before emitting a configuration.
pub(crate) fn check_host_processes(server: &process::Identity, status: &Value) -> Result<()> {
    process::same_as("host-server", server)?;
    for holder in crate::holders::read(status)? {
        process::same_as("host-holder", &holder.process)?;
    }
    process::same_as("host-server", server)
}
pub fn check_layout(r: &mut Record, runner: &impl crate::native::Runner) -> Result<()> {
    let Some(app) = r.config.core_app().cloned() else {
        return Ok(());
    };
    let doc = runner.call(r, &strings(&["app-document"]))?;
    if app.space_id.is_none() && app.tab_id.is_none() {
        return crate::project::prepare(r, &app, &doc);
    }
    existing_layout(&app, &doc)
}
/// Explicit placement requires an existing space; App adoption may create its tab.
pub fn existing_layout(app: &Binding, doc: &Value) -> Result<()> {
    let (space_id, _) = app.local_ids()?;
    let spaces = doc["value"]["spaces"]
        .as_array()
        .ok_or("App layout unavailable; request withheld")?;
    let space = spaces
        .iter()
        .find(|s| s["id"].as_str() == Some(space_id))
        .ok_or("configured App space does not exist; request withheld")?;
    // App's SharedSpace defaults omitted tabs to an empty list.
    if let Some(tabs) = space.get("tabs") {
        tabs.as_array().ok_or("App tabs unavailable")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct ScriptedWriter {
        steps: VecDeque<io::Result<usize>>,
        written: Vec<u8>,
    }
    impl ScriptedWriter {
        fn new(steps: Vec<io::Result<usize>>) -> Self {
            Self {
                steps: steps.into(),
                written: Vec::new(),
            }
        }
    }
    impl Write for ScriptedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let step = self.steps.pop_front().unwrap()?;
            self.written.extend_from_slice(&buf[..step]);
            Ok(step)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn write_request_distinguishes_zero_byte_and_partial_write_failures() {
        let mut ok_writer = ScriptedWriter::new(vec![
            Err(io::Error::from(io::ErrorKind::Interrupted)),
            Ok(2),
            Ok(2),
        ]);
        write_request(&mut ok_writer, b"ping").unwrap();
        assert_eq!(ok_writer.written, b"ping");

        let mut pre_err =
            ScriptedWriter::new(vec![Err(io::Error::from(io::ErrorKind::WouldBlock))]);
        let error = write_request(&mut pre_err, b"ping").unwrap_err();
        assert!(!error.is::<PostWriteError>());

        let mut pre_zero = ScriptedWriter::new(vec![Ok(0)]);
        let error = write_request(&mut pre_zero, b"ping").unwrap_err();
        assert!(!error.is::<PostWriteError>());

        let mut post_err =
            ScriptedWriter::new(vec![Ok(2), Err(io::Error::from(io::ErrorKind::WouldBlock))]);
        let error = write_request(&mut post_err, b"ping").unwrap_err();
        assert!(error.is::<PostWriteError>());
        assert!(error.source().is_some());

        let mut post_zero = ScriptedWriter::new(vec![Ok(1), Ok(0)]);
        let error = write_request(&mut post_zero, b"ping").unwrap_err();
        assert!(error.is::<PostWriteError>());
    }

    #[test]
    fn decode_reply_preserves_native_failure_and_marks_envelope_errors_post_write() {
        let ok = decode_reply(json!({"jsonrpc":"2.0","id":1,"result":{"turn":3}})).unwrap();
        assert_eq!(ok["turn"], 3);

        let native = decode_reply(json!({
            "jsonrpc":"2.0","id":1,
            "error":{"code":-32000,"message":"blocked","data":{"kind":"blocked"}}
        }))
        .unwrap_err();
        assert!(native.is::<crate::failure::NativeFailure>());
        assert!(!native.is::<PostWriteError>());

        let bad_envelope = decode_reply(json!({"jsonrpc":"1.0","id":1,"result":{}})).unwrap_err();
        assert!(bad_envelope.is::<PostWriteError>());

        let missing_result = decode_reply(json!({"jsonrpc":"2.0","id":1})).unwrap_err();
        assert!(missing_result.is::<PostWriteError>());

        let null_error = decode_reply(json!({"jsonrpc":"2.0","id":1,"error":null})).unwrap_err();
        assert!(null_error.is::<PostWriteError>());
        assert!(!null_error.is::<crate::failure::NativeFailure>());

        let both = decode_reply(json!({
            "jsonrpc":"2.0","id":1,
            "result":{"turn":1},
            "error":{"code":-32000,"message":"blocked"}
        }))
        .unwrap_err();
        assert!(both.is::<PostWriteError>());
        assert!(!both.is::<crate::failure::NativeFailure>());

        let bad_code = decode_reply(json!({
            "jsonrpc":"2.0","id":1,
            "error":{"code":"bad","message":"blocked"}
        }))
        .unwrap_err();
        assert!(bad_code.is::<PostWriteError>());

        let missing_message = decode_reply(json!({
            "jsonrpc":"2.0","id":1,
            "error":{"code":-32000}
        }))
        .unwrap_err();
        assert!(missing_message.is::<PostWriteError>());
    }

    #[test]
    fn rpc_timeout_maps_would_block_and_timed_out_with_method_and_budget() {
        assert_eq!(format_duration(Duration::from_secs(75)), "75s");
        assert_eq!(format_duration(Duration::from_millis(120)), "120ms");
        let budget = RpcBudget::start("terminal.send", Duration::from_secs(75));
        for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut] {
            let mapped = map_read_error(io::Error::from(kind), budget);
            assert_eq!(mapped.kind(), io::ErrorKind::TimedOut);
            assert_eq!(
                mapped.to_string(),
                "core RPC terminal.send timed out after 75s waiting for response"
            );
        }
        let other = map_read_error(io::Error::from(io::ErrorKind::ConnectionReset), budget);
        assert_eq!(other.kind(), io::ErrorKind::ConnectionReset);
        assert!(
            RpcBudget::start("terminal.send", Duration::MAX)
                .remaining()
                .unwrap()
                .is_none()
        );
    }

    struct ScriptedTimedReader {
        steps: VecDeque<io::Result<Vec<u8>>>,
        sleep_per_read: Duration,
        timeouts: Vec<Option<Duration>>,
    }
    impl TimedRead for ScriptedTimedReader {
        fn set_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            self.timeouts.push(timeout);
            Ok(())
        }
        fn read_bytes(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !self.sleep_per_read.is_zero() {
                std::thread::sleep(self.sleep_per_read);
            }
            let next = self
                .steps
                .pop_front()
                .unwrap_or_else(|| Err(io::Error::from(io::ErrorKind::Interrupted)))?;
            let count = next.len().min(buf.len());
            buf[..count].copy_from_slice(&next[..count]);
            Ok(count)
        }
    }

    #[test]
    fn read_line_until_refreshes_timeout_and_enforces_deadline_across_interrupted_retries() {
        let mut recovered = ScriptedTimedReader {
            steps: VecDeque::from([
                Err(io::Error::from(io::ErrorKind::Interrupted)),
                Err(io::Error::from(io::ErrorKind::Interrupted)),
                Ok(b"{\"ok\":true}\n".to_vec()),
            ]),
            sleep_per_read: Duration::from_millis(5),
            timeouts: Vec::new(),
        };
        let line = read_line_until(
            &mut recovered,
            RpcBudget::start("terminal.send", Duration::from_secs(2)),
        )
        .unwrap();
        assert_eq!(line, b"{\"ok\":true}\n");
        assert_eq!(recovered.timeouts.len(), 3);
        assert!(recovered.timeouts[0].unwrap() >= recovered.timeouts[1].unwrap());
        assert!(recovered.timeouts[1].unwrap() >= recovered.timeouts[2].unwrap());

        let mut looping_eintr = ScriptedTimedReader {
            steps: VecDeque::new(),
            sleep_per_read: Duration::from_millis(20),
            timeouts: Vec::new(),
        };
        let started = Instant::now();
        let err = read_line_until(
            &mut looping_eintr,
            RpcBudget::start("terminal.send", Duration::from_millis(80)),
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_millis(400));
        assert!(looping_eintr.timeouts.len() >= 2);
        assert!(
            err.to_string()
                .contains("core RPC terminal.send timed out after 80ms waiting for response"),
            "{err}"
        );
    }
}
