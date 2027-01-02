#[path = "support/running_team.rs"]
mod running_team;

use crewmoor::{
    Result,
    config::{AgentKind, Runtime},
    feedback::{self, Context, Evidence, Registration},
    message::{
        self, Binding, Config, Message, NotStarted, Peer, SUBMISSION_UNCONFIRMED, Transport,
    },
    opencode::{
        Options,
        api::{Api, prompt_receipt, session_path},
        endpoint::Endpoint,
    },
    process,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::net::UnixListener,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn request(listener: TcpListener, status: u16, body: Value) -> thread::JoinHandle<(String, Value)> {
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut headers = String::new();
        let mut size = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                size = value.trim().parse().unwrap();
            }
            headers.push_str(&line);
        }
        let mut bytes = vec![0; size];
        reader.read_exact(&mut bytes).unwrap();
        let body_text = body.to_string();
        stream.write_all(format!("HTTP/1.1 {status} test\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body_text}",body_text.len()).as_bytes()).unwrap();
        (headers, serde_json::from_slice(&bytes).unwrap())
    })
}

#[test]
fn api_posts_the_exact_envelope_to_bound_a_once() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let received = request(
        listener,
        200,
        json!({"data":{"id":"msg_native_a","sessionID":"ses_bound_A","delivery":"queue","type":"user","time":{"created":1},"payload":{"text":"irrelevant projected value"}}}),
    );
    let api = Api::new(
        &format!("http://{address}"),
        "private-test-password",
        Duration::from_secs(5),
    )?;
    let text = r#"{"team":"中文","message":{"content":"{\"record\":\"Stop\"}"}}"#;
    let receipt = api.prompt("ses_bound_A", text)?;
    assert_eq!(receipt.session_id, "ses_bound_A");
    let (headers, body) = received.join().unwrap();
    assert!(headers.starts_with("POST /api/session/ses_bound_A/prompt HTTP/1.1\r\n"));
    assert!(headers.to_lowercase().contains("authorization: basic "));
    assert_eq!(body, json!({"text":text}));
    Ok(())
}

#[test]
fn wrong_native_receipt_never_becomes_a_new_binding() {
    for value in [
        json!({"data":{"id":"msg_1","sessionID":"ses_B","delivery":"queue"}}),
        json!({"data":{"id":"msg_1","sessionID":"ses_A","delivery":"unexpected"}}),
        json!({"data":{"sessionID":"ses_A","delivery":"queue"}}),
    ] {
        assert!(prompt_receipt("ses_A", value).is_err());
    }
    assert_eq!(
        session_path("ses_/A", Some("prompt")).unwrap(),
        "/api/session/ses_%2FA/prompt"
    );
}

#[test]
fn api_rejects_foreign_endpoint_and_preserves_native_error() -> Result<()> {
    for url in [
        "https://127.0.0.1:42/",
        "http://example.com:42/",
        "http://127.0.0.1:42/wrong",
        "http://127.0.0.1:42/?new=1",
    ] {
        assert!(Api::new(url, "p", Duration::from_secs(1)).is_err());
    }
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = request(
        listener,
        404,
        json!({"_tag":"SessionNotFoundError","sessionID":"ses_absent"}),
    );
    let api = Api::new(&format!("http://{address}"), "p", Duration::from_secs(5))?;
    let error = api
        .prompt("ses_absent", "one attempt")
        .unwrap_err()
        .to_string();
    assert!(error.contains("404"));
    assert!(error.contains("SessionNotFoundError"));
    server.join().unwrap();
    Ok(())
}

#[test]
fn explicit_v2_options_and_prompt_do_not_invent_root_model_flags() -> Result<()> {
    let kind: AgentKind = serde_json::from_value(json!("opencode"))?;
    assert_eq!(kind.name(), "opencode");
    assert!(crewmoor::config::validate_args(&kind, &["--model".into(), "x".into()]).is_err());
    crewmoor::config::initial_prompt(&kind, Some("启动：中文 \"原样\""))?;
    let options: Options =
        serde_json::from_value(json!({"agent":"build","model":{"id":"m","providerID":"p"}}))?;
    options.validate()?;
    assert!(
        options
            .check_session(&json!({"agent":"other","model":{"id":"m","providerID":"p"}}))
            .is_err()
    );
    assert!(
        options
            .check_session(&json!({"agent":"build","model":{"id":"other","providerID":"p"}}))
            .is_err()
    );
    options.check_session(&json!({"agent":"build","model":{"id":"m","providerID":"p"}}))?;
    assert_eq!(
        options.session_payload(std::path::Path::new("/tmp/work"), "dev"),
        json!({"title":"dev","location":{"directory":"/tmp/work"},"agent":"build","model":{"id":"m","providerID":"p"}})
    );
    Ok(())
}

#[test]
fn api_preserves_http_status_on_non_json_error_body() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
        }
        stream
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 11\r\nConnection: close\r\n\r\nplain error")
            .unwrap();
    });
    let api = Api::new(&format!("http://{address}"), "p", Duration::from_secs(5))?;
    let err = api.get("/api/info").unwrap_err().to_string();
    assert!(err.contains("502"), "{err}");
    assert!(err.contains("plain error"), "{err}");
    server.join().unwrap();
    Ok(())
}

struct VerifyBehavior {
    info_delay: Duration,
    session_delay: Duration,
    info_body: Value,
    session_body: Value,
    slow_after_prompt: Option<Duration>,
    requests: Vec<String>,
}

struct VerifyServer {
    address: SocketAddr,
    behavior: Arc<Mutex<VerifyBehavior>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl VerifyServer {
    fn start(info_delay: Duration, session_delay: Duration) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let pid = std::process::id();
        let behavior = Arc::new(Mutex::new(VerifyBehavior {
            info_delay,
            session_delay,
            info_body: json!({"pid": pid, "version": "opencode v2.2.5"}),
            session_body: json!({"data": {"id": "ses_bound_A"}}),
            slow_after_prompt: None,
            requests: Vec::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::clone(&behavior);
        let done = Arc::clone(&stop);
        let handle = thread::spawn(move || run_verify_server(listener, done, shared));
        Ok(Self {
            address,
            behavior,
            stop,
            handle: Some(handle),
        })
    }

    fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    fn requests(&self) -> Vec<String> {
        self.behavior.lock().unwrap().requests.clone()
    }

    fn clear_requests(&self) {
        self.behavior.lock().unwrap().requests.clear();
    }
}

fn run_verify_server(
    listener: TcpListener,
    done: Arc<AtomicBool>,
    shared: Arc<Mutex<VerifyBehavior>>,
) {
    for incoming in listener.incoming() {
        if done.load(Ordering::SeqCst) {
            break;
        }
        if let Ok(stream) = incoming {
            serve_verify_request(stream, &shared);
        }
    }
}

impl Drop for VerifyServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.address);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_verify_request(mut stream: TcpStream, behavior: &Arc<Mutex<VerifyBehavior>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Some((method, path)) = read_http_request(&stream) else {
        return;
    };
    let (delay, status, body) = verify_reply(behavior, &method, &path);
    if !delay.is_zero() {
        thread::sleep(delay);
    }
    let text = body.to_string();
    let response = format!(
        "HTTP/1.1 {status} test\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn read_http_request(stream: &TcpStream) -> Option<(String, String)> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    drain_http_body(&mut reader);
    Some((method, path))
}

fn drain_http_body(reader: &mut BufReader<TcpStream>) {
    let mut size = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            size = value.trim().parse().unwrap_or(0);
        }
    }
    if size > 0 {
        let mut body = vec![0; size];
        let _ = reader.read_exact(&mut body);
    }
}

fn verify_reply(
    behavior: &Mutex<VerifyBehavior>,
    method: &str,
    path: &str,
) -> (Duration, u16, Value) {
    let mut state = behavior.lock().unwrap();
    state.requests.push(format!("{method} {path}"));
    match (method, path) {
        ("GET", "/api/info") => (state.info_delay, 200, state.info_body.clone()),
        ("GET", "/api/session/ses_bound_A") => {
            (state.session_delay, 200, state.session_body.clone())
        }
        ("POST", "/api/session/ses_bound_A/prompt") => prompt_reply(&mut state),
        _ => (Duration::ZERO, 404, json!({"error": "unexpected path"})),
    }
}

fn prompt_reply(state: &mut VerifyBehavior) -> (Duration, u16, Value) {
    if let Some(slow) = state.slow_after_prompt {
        state.info_delay = slow;
        state.session_delay = slow;
    }
    (
        Duration::ZERO,
        200,
        json!({"data": {"id": "msg_native_1", "sessionID": "ses_bound_A", "delivery": "queue"}}),
    )
}

fn synthetic_endpoint(url: String) -> Result<Endpoint> {
    let current = process::identity(std::process::id())?;
    Ok(Endpoint {
        instance: "inst-verify-test".into(),
        session_id: "ses_bound_A".into(),
        url,
        password: "private-test-password".into(),
        version: Some("opencode v2.2.5".into()),
        launcher: current.clone(),
        server: current.clone(),
        tui: current,
    })
}

#[test]
fn endpoint_verify_shares_one_deadline_across_both_requests() -> Result<()> {
    let server = VerifyServer::start(Duration::from_millis(450), Duration::from_millis(450))?;
    let endpoint = synthetic_endpoint(server.url())?;
    let started = Instant::now();
    let result = endpoint.verify(Duration::from_millis(700));
    let elapsed = started.elapsed();
    assert!(
        result.is_err(),
        "combined 900ms requests must fail 700ms budget"
    );
    assert!(
        elapsed < Duration::from_millis(1200),
        "verify must not grant a second full timeout budget; elapsed={elapsed:?}"
    );
    assert_eq!(
        server.requests(),
        vec!["GET /api/info", "GET /api/session/ses_bound_A"]
    );
    Ok(())
}

#[test]
fn endpoint_verify_skips_next_request_when_budget_exhausted() -> Result<()> {
    let server = VerifyServer::start(Duration::ZERO, Duration::ZERO)?;
    let endpoint = synthetic_endpoint(server.url())?;
    assert!(endpoint.verify(Duration::ZERO).is_err());
    assert!(
        server.requests().is_empty(),
        "zero budget must not issue /api/info: {:?}",
        server.requests()
    );

    server.behavior.lock().unwrap().info_delay = Duration::from_millis(400);
    assert!(endpoint.verify(Duration::from_millis(150)).is_err());
    assert_eq!(
        server.requests(),
        vec!["GET /api/info"],
        "timed-out /api/info must not proceed to /api/session or retry"
    );
    Ok(())
}

#[test]
fn endpoint_verify_fast_response_passes_and_keeps_identity_checks() -> Result<()> {
    let server = VerifyServer::start(Duration::ZERO, Duration::ZERO)?;
    let endpoint = synthetic_endpoint(server.url())?;
    let session = endpoint.verify(Duration::from_secs(2))?;
    assert_eq!(session["id"], "ses_bound_A");
    assert_eq!(
        server.requests(),
        vec!["GET /api/info", "GET /api/session/ses_bound_A"]
    );

    // Version text changes or omitted version on /api/info do not block verification;
    // version_changed still surfaces the drift for diagnostics.
    server.clear_requests();
    let drifted = json!({"pid": std::process::id(), "version": "opencode v9.9.9"});
    server.behavior.lock().unwrap().info_body = drifted.clone();
    assert_eq!(
        endpoint.version_changed(&drifted),
        Some(Some("opencode v9.9.9".into()))
    );
    let session = endpoint.verify(Duration::from_secs(2))?;
    assert_eq!(session["id"], "ses_bound_A");
    assert_eq!(
        server.requests(),
        vec!["GET /api/info", "GET /api/session/ses_bound_A"]
    );

    server.clear_requests();
    let omitted = json!({"pid": std::process::id()});
    server.behavior.lock().unwrap().info_body = omitted.clone();
    assert_eq!(endpoint.version_changed(&omitted), Some(None));
    assert_eq!(
        endpoint.version_changed(&json!({"pid": std::process::id(), "version": "bad\nver"})),
        Some(None)
    );
    assert_eq!(
        endpoint.version_changed(&json!({"pid": std::process::id(), "version": 42})),
        Some(None)
    );
    let session = endpoint.verify(Duration::from_secs(2))?;
    assert_eq!(session["id"], "ses_bound_A");

    server.clear_requests();
    let pid = std::process::id();
    server.behavior.lock().unwrap().info_body =
        json!({"pid": pid + 1, "version": "opencode v2.2.5"});
    assert!(endpoint.verify(Duration::from_secs(2)).is_err());
    assert_eq!(server.requests(), vec!["GET /api/info"]);

    server.clear_requests();
    server.behavior.lock().unwrap().info_body = json!({"pid": pid, "version": "opencode v2.2.5"});
    server.behavior.lock().unwrap().session_body = json!({"data": {"id": "ses_other"}});
    assert!(endpoint.verify(Duration::from_secs(2)).is_err());

    server.clear_requests();
    server.behavior.lock().unwrap().session_body = json!({"data": {"id": "ses_bound_A"}});
    let mut wrong_process = endpoint;
    wrong_process.server.start_ticks = "0".into();
    assert!(wrong_process.verify(Duration::from_secs(2)).is_err());
    assert!(server.requests().is_empty());
    Ok(())
}

struct DeadlineTransport {
    deadline: Instant,
    expire_on_prompt: Cell<bool>,
}

impl DeadlineTransport {
    fn new(budget: Duration) -> Self {
        Self {
            deadline: Instant::now() + budget,
            expire_on_prompt: Cell::new(false),
        }
    }
}

impl Transport for DeadlineTransport {
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    fn call(&self, _: &Config, args: &[String]) -> Result<Value> {
        if self.remaining().is_zero() {
            return Err(NotStarted.into());
        }
        let slices: Vec<&str> = args.iter().map(String::as_str).collect();
        match slices.as_slice() {
            ["agent", "get", pane] => Ok(fake_tui_agent(pane)),
            ["pane", "process-info", "--pane", id] => Ok(fake_tui_processes(id)),
            _ => Err("OpenCode send must not invoke terminal prompt".into()),
        }
    }

    fn session_prompt(
        &self,
        config: &Config,
        member: &message::Member,
        text: &str,
    ) -> Result<crewmoor::opencode::api::PromptReceipt> {
        let budget = if self.expire_on_prompt.get() {
            Duration::ZERO
        } else {
            self.remaining()
        };
        crewmoor::opencode::binding::prompt(config, member, text, budget)
    }
}

fn fake_tui_agent(pane: &str) -> Value {
    let (kind, session) = if pane == "pW" {
        (
            "opencode",
            json!({"kind": "id", "value": "ses_bound_A", "source": "herdr:opencode", "agent": "opencode"}),
        )
    } else {
        (
            "codex",
            json!({"kind": "id", "value": "ses_dispatcher", "source": "herdr:codex", "agent": "codex"}),
        )
    };
    json!({
        "agent": {
            "agent": kind,
            "pane_id": pane,
            "terminal_id": format!("{pane}-terminal"),
            "workspace_id": "owned-workspace",
            "agent_session": session
        }
    })
}

fn fake_tui_processes(pane: &str) -> Value {
    let name = if pane == "pW" { "opencode" } else { "codex" };
    json!({
        "process_info": {
            "pane_id": pane,
            "foreground_processes": [{"name": name, "pid": std::process::id()}]
        }
    })
}

fn register_member(
    registry: &Path,
    cwd: &Path,
    role: &str,
    agent: AgentKind,
    session_id: &str,
) -> Result<Context> {
    feedback::register(
        registry,
        Registration {
            team: "opencode-deadline-test".into(),
            role: role.into(),
            task: "synthetic-deadline".into(),
            cwd: cwd.into(),
            agent,
            agent_version: Some("opencode v2.2.5".into()),
            evidence: Evidence::Synthetic,
            native_session_id: Some(session_id.into()),
        },
    )
}

struct SendFixture {
    _root: tempfile::TempDir,
    _listener: UnixListener,
    server: VerifyServer,
    binding: Binding,
    msg: Message,
}

fn send_fixture() -> SendFixture {
    let root = tempfile::tempdir().unwrap();
    let registry = root.path().join("registry");
    let cwd = std::env::current_dir().unwrap();
    let current_exe = std::env::current_exe().unwrap();
    let dispatcher = register_member(
        &registry,
        &cwd,
        "dispatcher",
        AgentKind::Codex,
        "ses_dispatcher",
    )
    .unwrap();
    let worker = register_member(
        &registry,
        &cwd,
        "worker",
        AgentKind::OpenCode,
        "ses_bound_A",
    )
    .unwrap();
    let server = VerifyServer::start(Duration::ZERO, Duration::ZERO).unwrap();
    let mut endpoint = synthetic_endpoint(server.url()).unwrap();
    endpoint.instance = worker.instance.clone();
    endpoint.save(&registry).unwrap();

    let socket = root.path().join("container.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut config = Config {
        team_config: None,
        worker_constraint: None,
        runtime: Runtime::Tui,
        host_spec: None,
        runtime_binary: "/unused/herdr".into(),
        socket,
        feedback_registry: registry,
        dispatcher: Peer {
            instance: dispatcher.instance,
            handle: "pD".into(),
            agent_executable: Some(current_exe.clone()),
            launch: None,
        },
        worker: Peer {
            instance: worker.instance,
            handle: "pW".into(),
            agent_executable: Some(current_exe),
            launch: None,
        },
    };
    running_team::configure(
        &mut config,
        "opencode-deadline-test",
        "dispatcher",
        "worker",
    );
    let binding = Binding::bind(config, &DeadlineTransport::new(Duration::from_secs(5))).unwrap();
    let msg = Message {
        id: "msg-deadline-1".into(),
        from: "dispatcher".into(),
        to: "worker".into(),
        from_host: None,
        to_host: None,
        from_session_ref: None,
        to_session_ref: None,
        reply_to: None,
        content: "hello".into(),
        handoff: None,
        reply_by: None,
        sla_hint: None,
    };
    SendFixture {
        _root: root,
        _listener: listener,
        server,
        binding,
        msg,
    }
}

#[test]
fn opencode_send_distinguishes_not_submitted_and_unconfirmed_on_deadline() {
    let fixture = send_fixture();

    // 1. Pre-submit Endpoint::verify combined timeout -> not-submitted, zero POSTs.
    fixture.server.clear_requests();
    {
        let mut state = fixture.server.behavior.lock().unwrap();
        state.info_delay = Duration::from_millis(450);
        state.session_delay = Duration::from_millis(450);
    }
    let pre_err = message::send(
        &fixture.binding,
        &fixture.msg,
        &DeadlineTransport::new(Duration::from_millis(700)),
    )
    .unwrap_err();
    assert!(
        !pre_err.to_string().starts_with(SUBMISSION_UNCONFIRMED),
        "pre-submit verify timeout must stay not-submitted: {pre_err}"
    );
    assert!(
        !fixture
            .server
            .requests()
            .iter()
            .any(|r| r.starts_with("POST ")),
        "pre-submit timeout must never POST prompt: {:?}",
        fixture.server.requests()
    );

    // 2. Zero budget right before session_prompt -> NotStarted, not-submitted, zero POSTs.
    fixture.server.clear_requests();
    {
        let mut state = fixture.server.behavior.lock().unwrap();
        state.info_delay = Duration::ZERO;
        state.session_delay = Duration::ZERO;
    }
    let zero_transport = DeadlineTransport::new(Duration::from_secs(5));
    zero_transport.expire_on_prompt.set(true);
    let zero_err = message::send(&fixture.binding, &fixture.msg, &zero_transport).unwrap_err();
    assert!(
        zero_err.is::<NotStarted>(),
        "expected NotStarted: {zero_err}"
    );
    assert!(!zero_err.to_string().starts_with(SUBMISSION_UNCONFIRMED));
    assert!(
        !fixture
            .server
            .requests()
            .iter()
            .any(|r| r.starts_with("POST "))
    );

    // 3. Post-submit Endpoint::verify combined timeout -> SUBMISSION_UNCONFIRMED, exactly 1 POST.
    fixture.server.clear_requests();
    {
        let mut state = fixture.server.behavior.lock().unwrap();
        state.info_delay = Duration::ZERO;
        state.session_delay = Duration::ZERO;
        state.slow_after_prompt = Some(Duration::from_millis(450));
    }
    let post_err = message::send(
        &fixture.binding,
        &fixture.msg,
        &DeadlineTransport::new(Duration::from_millis(750)),
    )
    .unwrap_err();
    let post_text = post_err.to_string();
    assert!(
        post_text.starts_with(SUBMISSION_UNCONFIRMED),
        "post-submit verify timeout must report SUBMISSION_UNCONFIRMED: {post_text}"
    );
    assert!(
        post_text.contains("do not automatically resend"),
        "post-submit error must forbid automatic resend: {post_text}"
    );
    let post_count = fixture
        .server
        .requests()
        .iter()
        .filter(|r| r.as_str() == "POST /api/session/ses_bound_A/prompt")
        .count();
    assert_eq!(post_count, 1, "prompt must be submitted once without retry");
}
