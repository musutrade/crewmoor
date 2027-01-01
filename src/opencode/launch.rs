//! A foreground TUI parent holds the native stdio lease; never a service manager.
use super::{api::Api, endpoint::Endpoint, prepare};
use crate::{
    Result,
    config::Config,
    feedback::{self, model},
    process,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::{Child, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub fn run(args: &[String]) -> Result<()> {
    let launch = prepare::read()?;
    let config = &launch.config;
    if args != prepare::arguments(config) && args != prepare::tui_arguments(config) {
        return Err("OpenCode launch arguments differ from owned config".into());
    }
    let context = launch_context(config)?;
    let image = process::Executable::capture(&config.agent_executable)?;
    let password = uuid::Uuid::new_v4().simple().to_string();
    let mut server = start_server(&launch, &password)?;
    let mut sse = None;
    let result = interact(&launch, &context, &password, &image, &mut server, &mut sse);
    finish(&launch.root, result, server, sse)
}
fn finish(
    root: &Path,
    result: Result<()>,
    mut server: Child,
    sse: Option<super::events::SseHandle>,
) -> Result<()> {
    drop(server.stdin.take());
    // Bounded shutdown budget (5s server + 0.5s SSE) aligned strictly inside `Endpoint::confirm_exit` (8s).
    let ended = wait_server(&mut server, Duration::from_secs(5));
    if let Some(handle) = sse {
        let _ = handle.join_within(Duration::from_millis(500));
    }
    save_exit(root, &result, &ended)?;
    result?;
    let status = ended?;
    if !status.success() {
        return Err(format!("private OpenCode service exited unsuccessfully ({status})").into());
    }
    Ok(())
}
fn wait_server(server: &mut Child, limit: Duration) -> std::io::Result<std::process::ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = server.try_wait()? {
            return Ok(status);
        }
        if start.elapsed() >= limit {
            kill_server_group(server);
            return server.wait();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn kill_server_group(server: &mut Child) {
    #[cfg(target_os = "linux")]
    if let Ok(pid) = libc::pid_t::try_from(server.id())
        && pid > 0
        // SAFETY: getpgid reads the process group of the still-unwaited child PID.
        && unsafe { libc::getpgid(pid) } == pid
    {
        // SAFETY: pid is confirmed to be the leader of its own process group.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = server.kill();
}
fn launch_context(config: &Config) -> Result<feedback::Context> {
    let registry = config
        .feedback_registry
        .as_ref()
        .ok_or("missing feedback_registry")?;
    let instance = config
        .feedback_instance
        .as_deref()
        .ok_or("missing feedback instance")?;
    model::load_for_agent(registry, instance, &crate::config::AgentKind::OpenCode)
}

fn start_server(launch: &prepare::Launch, password: &str) -> Result<Child> {
    let mut command = launch.command()?;
    command
        .args(["serve", "--stdio", "--port", "0", "--hostname", "127.0.0.1"])
        .current_dir(&launch.config.cwd)
        .env("OPENCODE_PASSWORD", password)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(
            fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(launch.root.join("opencode-server.stderr"))?,
        );
    for key in crate::app::CHILD_MARKERS {
        command.env_remove(key);
    }
    if let Some(instance) = &launch.config.feedback_instance {
        command.env(crate::feedback::INSTANCE_ENV, instance);
    }
    for key in [
        "HC_SOCKET",
        "HC_SESSION",
        "HC_TERMINAL_ID",
        "HC_TERMINAL_SOCKET",
        "HC_SCOPE",
        "HC_RUNTIME",
    ] {
        command.env_remove(key);
    }
    command.env_remove(prepare::LAUNCH_ENV);
    Ok(command.spawn()?)
}

fn ready(server: &mut Child) -> Result<String> {
    let stdout = server
        .stdout
        .take()
        .ok_or("missing native stdio readiness")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let read = (&mut reader).take(1_048_577).read_line(&mut line);
        let _ = tx.send(read.map(|_| line));
        let _ = std::io::copy(&mut reader, &mut std::io::sink());
    });
    let line = rx.recv_timeout(Duration::from_secs(20))??;
    if line.len() > 1_048_576 {
        return Err("OpenCode readiness output exceeds 1 MiB".into());
    }
    let value: Value = serde_json::from_str(&line)?;
    crate::native::text(&value, "/url")
}

struct Connected {
    url: String,
    password: String,
    info: Value,
    session: String,
}

fn connect(
    config: &Config,
    context: &feedback::Context,
    password: &str,
    image: &process::Executable,
    server: &mut Child,
    sse: &mut Option<super::events::SseHandle>,
) -> Result<Connected> {
    let url = ready(server)?;
    let api = Api::new(&url, password, Duration::from_secs(10))?;
    let info = api.get("/api/info")?;
    check_server(config, server, &info, image)?;
    let session = create_session(config, context, &api)?;
    *sse = Some(super::events::start(config, context, &url, password)?);
    Ok(Connected {
        url,
        password: password.into(),
        info,
        session,
    })
}
fn create_session(config: &Config, context: &feedback::Context, api: &Api) -> Result<String> {
    let options = config.opencode.clone().unwrap_or_default();
    let made = api.post(
        "/api/session",
        &options.session_payload(&config.cwd, &config.role),
    )?;
    let session = crate::native::text(&made, "/data/id")?;
    let fact = api.session(&session)?;
    options.check_session(&fact)?;
    super::events::enroll(config, context, &made["data"])?;
    if let Some(guard) = &config.tool_guard {
        guard.bind_opencode(config, &made["data"])?;
    }
    Ok(session)
}
fn interact(
    launch: &prepare::Launch,
    context: &feedback::Context,
    password: &str,
    image: &process::Executable,
    server: &mut Child,
    sse: &mut Option<super::events::SseHandle>,
) -> Result<()> {
    let config = &launch.config;
    let connected = connect(config, context, password, image, server, sse)?;
    let mut tui = start_tui(launch, &connected)?;
    let recorded = publish(config, context, &connected, server, &tui);
    if recorded.is_err() {
        let _ = tui.kill();
    }
    let ended = tui.wait();
    recorded?;
    if !ended?.success() {
        return Err("OpenCode TUI exited unsuccessfully".into());
    }
    Ok(())
}
fn publish(
    config: &Config,
    context: &feedback::Context,
    connected: &Connected,
    server: &Child,
    tui: &Child,
) -> Result<()> {
    let endpoint = endpoint(context, connected, server, tui)?;
    endpoint.save(
        config
            .feedback_registry
            .as_ref()
            .ok_or("missing registry")?,
    )
}

fn check_server(
    config: &Config,
    server: &Child,
    info: &Value,
    image: &process::Executable,
) -> Result<()> {
    if info["pid"].as_u64() != Some(u64::from(server.id())) {
        return Err("private native server returned a different PID".into());
    }
    process::agent_identity(server.id(), process::Expected::Image(image), &config.cwd)?;
    Ok(())
}

fn start_tui(launch: &prepare::Launch, connected: &Connected) -> Result<Child> {
    let config = &launch.config;
    let mut command = launch.command()?;
    command
        .args(["--server", &connected.url, "--session", &connected.session])
        .args(prepare::arguments(config))
        .env("OPENCODE_PASSWORD", &connected.password)
        .env_remove(prepare::LAUNCH_ENV)
        .current_dir(&config.cwd);
    Ok(command.spawn()?)
}

fn endpoint(
    context: &feedback::Context,
    connected: &Connected,
    server: &Child,
    tui: &Child,
) -> Result<Endpoint> {
    Ok(Endpoint {
        instance: context.instance.clone(),
        session_id: connected.session.clone(),
        url: connected.url.clone(),
        password: connected.password.clone(),
        version: super::endpoint::reported_version(&connected.info),
        launcher: process::identity(std::process::id())?,
        server: process::identity(server.id())?,
        tui: process::identity(tui.id())?,
    })
}

fn save_exit(
    root: &Path,
    result: &Result<()>,
    ended: &std::io::Result<std::process::ExitStatus>,
) -> Result<()> {
    let value = json!({"tui_result":result.as_ref().map_err(|e|e.to_string()),"native_lease_closed":true,"server_exit":ended.as_ref().map(|s|s.code()).map_err(|e|e.to_string())});
    model::write_new(
        &root.join("opencode-exit.json"),
        &serde_json::to_vec(&value)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_server_kills_hung_child_and_process_group_after_budget() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let status = wait_server(&mut child, Duration::from_millis(10)).unwrap();
        assert!(!status.success());
    }
}
