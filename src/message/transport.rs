use super::Config;
use crate::{Result, config::Runtime, failure::NativeFailure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// A native call refused before any CLI process was started; nothing was submitted.
#[derive(Debug)]
pub struct NotStarted;
impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("native call budget exhausted; call not started")
    }
}
impl std::error::Error for NotStarted {}
/// Explicit override (milliseconds) for `Native` `herdr-core` `terminal.send` RPC read timeout.
pub const CORE_SEND_TIMEOUT_ENV: &str = "CREWMOOR_CORE_SEND_TIMEOUT_MS";
/// Default timeout for fast non-send native RPCs and TUI CLI calls.
const DEFAULT_NATIVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default `herdr-core` (`hc 0.1.23`) `draft_wait` hold window before pasting into a terminal.
const DEFAULT_HERDR_CORE_DRAFT_WAIT: Duration = Duration::from_secs(60);
/// Margin added on top of `draft_wait` for `Native` `terminal.send` (~3s quiet + `started` check).
const CORE_SEND_MARGIN: Duration = Duration::from_secs(15);
/// Margin added on top of `draft_wait` before orphan `.pending` ticket reconciliation is allowed.
const CORE_RECONCILE_QUIET_MARGIN: Duration = Duration::from_secs(5);
/// Safety upper bound for reading `herdr-core/config.toml` (large enough for heavily commented
/// configs while still preventing unbounded memory reads; oversized/unreadable configs fail closed
/// during `reconcile` rather than silently shortening `draft_wait`).
const MAX_HERDR_CORE_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum post-submit wait of a Hook forward (`SessionStart`, `Stop`, `SessionEnd`,
/// `PreInvocation`) for the Antigravity claim, further bounded by the shared forwarding
/// deadline (8s default) so recheck, revocation, unconfirmed note and native reply finish
/// inside the 10s outer Hook timeout.
const BOUNDED_CLAIM_WINDOW: Duration = Duration::from_secs(6);
/// Lifetime of an Antigravity ticket queued behind the receiver's working turn.
/// Aligned with settled ticket retention (24 h) so long turns do not drop valid
/// queued deliveries; `team stop` still revokes unclaimed tickets immediately.
const TICKET_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Pre-submit error raised when an existing `herdr-core/config.toml` cannot be safely read
/// or parsed and no explicit `CREWMOOR_CORE_SEND_TIMEOUT_MS` override was supplied.
#[derive(Debug)]
pub struct CoreTimeoutConfigError(String);
impl std::fmt::Display for CoreTimeoutConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for CoreTimeoutConfigError {}

#[derive(Deserialize)]
struct HerdrCoreConfig {
    draft_wait: Option<toml::Value>,
}

/// Read timeout for `Native` `herdr-core` `terminal.send` calls.
/// Honors `CREWMOOR_CORE_SEND_TIMEOUT_MS` when positive; otherwise covers at least
/// `max(60s, herdr-core draft_wait) + 15s` (>= 75s) so normal `draft_wait` queuing
/// does not disconnect early and cancel delivery. Fails closed before submit if an
/// existing `herdr-core/config.toml` cannot be safely read or parsed.
pub fn core_send_timeout() -> Result<Duration> {
    let raw = std::env::var(CORE_SEND_TIMEOUT_ENV).ok();
    let config = herdr_core_config_path();
    resolve_core_send_timeout(raw.as_deref(), config.as_deref())
}

/// Minimum age a core Antigravity `.pending` ticket must reach before orphan reconciliation
/// may assume any `herdr-core` `draft_wait` hold has elapsed (`>= 65s`).
/// Fails closed if `herdr-core/config.toml` exists but cannot be safely read or parsed.
pub(crate) fn core_reconcile_wait() -> Result<Duration> {
    reconcile_wait_for_config(herdr_core_config_path().as_deref())
}

#[derive(Clone, Copy)]
enum ConfigPurpose {
    Send,
    Reconcile,
}

pub(crate) fn resolve_core_send_timeout(
    raw_env: Option<&str>,
    config_path: Option<&Path>,
) -> Result<Duration> {
    if let Some(override_timeout) = parse_timeout_env(raw_env) {
        return Ok(override_timeout);
    }
    let draft_wait = read_herdr_core_draft_wait(config_path, ConfigPurpose::Send)?;
    Ok(draft_wait
        .max(DEFAULT_HERDR_CORE_DRAFT_WAIT)
        .saturating_add(CORE_SEND_MARGIN))
}

fn reconcile_wait_for_config(config_path: Option<&Path>) -> Result<Duration> {
    let draft_wait = read_herdr_core_draft_wait(config_path, ConfigPurpose::Reconcile)?;
    Ok(draft_wait
        .max(DEFAULT_HERDR_CORE_DRAFT_WAIT)
        .saturating_add(CORE_RECONCILE_QUIET_MARGIN))
}

fn parse_timeout_env(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

fn herdr_core_config_path() -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    herdr_core_config_path_from(xdg.as_deref(), home.as_deref())
}

fn herdr_core_config_path_from(
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(dir) = xdg.map(Path::new).filter(|p| p.is_absolute()) {
        return Some(dir.join("herdr-core/config.toml"));
    }
    let home = home.map(Path::new).filter(|p| p.is_absolute())?;
    Some(home.join(".config/herdr-core/config.toml"))
}

fn config_error(path: &Path, detail: &str, purpose: ConfigPurpose) -> Box<dyn std::error::Error> {
    match purpose {
        ConfigPurpose::Send => Box::new(CoreTimeoutConfigError(format!(
            "herdr-core config {} {detail}; fix the config or set {CORE_SEND_TIMEOUT_ENV} explicitly",
            path.display()
        ))),
        ConfigPurpose::Reconcile => format!(
            "herdr-core config {} {detail}; reconcile requires a readable, valid herdr-core/config.toml to confirm the draft_wait window",
            path.display()
        )
        .into(),
    }
}

fn read_herdr_core_draft_wait(path: Option<&Path>, purpose: ConfigPurpose) -> Result<Duration> {
    let Some(path) = path else {
        return Ok(DEFAULT_HERDR_CORE_DRAFT_WAIT);
    };
    let Some(text) = read_regular_config_text(path, purpose)? else {
        return Ok(DEFAULT_HERDR_CORE_DRAFT_WAIT);
    };
    parse_draft_wait_toml(&text).map_err(|detail| config_error(path, &detail, purpose))
}

fn read_regular_config_text(path: &Path, purpose: ConfigPurpose) -> Result<Option<String>> {
    match fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(config_error(
            path,
            &format!("unreadable ({error})"),
            purpose,
        )),
        Ok(meta) => read_existing_config_text(path, &meta, purpose).map(Some),
    }
}

fn read_existing_config_text(
    path: &Path,
    meta: &fs::Metadata,
    purpose: ConfigPurpose,
) -> Result<String> {
    if !meta.is_file() {
        return Err(config_error(path, "is not a regular file", purpose));
    }
    let file =
        fs::File::open(path).map_err(|error| config_error(path, &error.to_string(), purpose))?;
    let bytes = crate::fs_util::read_bounded(file, MAX_HERDR_CORE_CONFIG_BYTES, "herdr-core")
        .map_err(|error| config_error(path, &error.to_string(), purpose))?;
    String::from_utf8(bytes).map_err(|error| config_error(path, &error.to_string(), purpose))
}

fn parse_draft_wait_toml(text: &str) -> std::result::Result<Duration, String> {
    let parsed: HerdrCoreConfig =
        toml::from_str(text).map_err(|error| format!("invalid TOML ({error})"))?;
    let Some(value) = parsed.draft_wait.as_ref() else {
        return Ok(DEFAULT_HERDR_CORE_DRAFT_WAIT);
    };
    parse_draft_wait_value(value)
}

fn parse_draft_wait_value(value: &toml::Value) -> std::result::Result<Duration, String> {
    match value {
        toml::Value::Integer(secs) => Ok(Duration::from_secs(u64::try_from(*secs).unwrap_or(0))),
        toml::Value::Float(secs) => parse_draft_wait_float(*secs),
        _ => Err("has invalid non-numeric draft_wait".into()),
    }
}

fn parse_draft_wait_float(secs: f64) -> std::result::Result<Duration, String> {
    if !secs.is_finite() {
        return Err("has non-finite draft_wait".into());
    }
    if secs <= 0.0 {
        return Ok(Duration::ZERO);
    }
    Duration::try_from_secs_f64(secs).map_err(|_| "has out-of-range draft_wait".into())
}
pub trait Transport {
    fn call(&self, config: &Config, args: &[String]) -> Result<Value>;
    fn remaining(&self) -> Duration {
        Duration::from_secs(10)
    }
    /// How long a send waits for the Antigravity Hook claim, measured from submission.
    fn claim_window(&self) -> Duration {
        self.remaining()
    }
    /// How long an Antigravity ticket stays claimable when the receiver was working.
    fn ticket_ttl(&self) -> Duration {
        TICKET_TTL
    }
    fn session_prompt(
        &self,
        config: &Config,
        member: &super::Member,
        text: &str,
    ) -> Result<crate::opencode::api::PromptReceipt> {
        crate::opencode::binding::prompt(config, member, text, self.remaining())
    }
}
pub struct Native;
impl Transport for Native {
    fn call(&self, config: &Config, args: &[String]) -> Result<Value> {
        call_within(config, args, native_call_limit(config, args)?)
    }
}
fn native_call_limit(config: &Config, args: &[String]) -> Result<Duration> {
    if is_core_send(config, args) {
        return core_send_timeout();
    }
    Ok(DEFAULT_NATIVE_TIMEOUT)
}
fn is_core_send(config: &Config, args: &[String]) -> bool {
    config.runtime == Runtime::Core && args.first().map(String::as_str) == Some("send")
}
/// Native calls sharing one total deadline; a call past it is refused, never started.
pub struct Bounded {
    deadline: Instant,
}
impl Bounded {
    pub fn new(budget: Duration) -> Self {
        Self::until(Instant::now() + budget)
    }
    /// Share a deadline with other bounded calls of the same callback.
    pub fn until(deadline: Instant) -> Self {
        Self { deadline }
    }
}
impl Transport for Bounded {
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
    fn claim_window(&self) -> Duration {
        self.remaining().min(BOUNDED_CLAIM_WINDOW)
    }
    fn session_prompt(
        &self,
        config: &Config,
        member: &super::Member,
        text: &str,
    ) -> Result<crate::opencode::api::PromptReceipt> {
        let left = self.remaining();
        if left.is_zero() {
            return Err(NotStarted.into());
        }
        crate::opencode::binding::prompt(config, member, text, left)
    }
    fn call(&self, config: &Config, args: &[String]) -> Result<Value> {
        let left = self.remaining();
        if left.is_zero() {
            return Err(NotStarted.into());
        }
        call_within(config, args, left)
    }
}
fn call_within(config: &Config, args: &[String], limit: Duration) -> Result<Value> {
    if config.runtime == Runtime::Core {
        return super::core::call(config, args, limit);
    }
    let mut cmd = crate::native::endpoint_command(&config.runtime_binary, &config.socket);
    let output = crate::transport::output_piped(cmd.args(args), limit)?;
    if !output.status.success() {
        let value = serde_json::from_slice(&output.stderr).unwrap_or(Value::Null);
        return Err(NativeFailure::decode(&value).into());
    }
    crate::native::payload(serde_json::from_slice(&output.stdout)?, &Runtime::Tui)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn core_send_timeout_scales_with_draft_wait_and_honors_env_override() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.toml");
        assert_eq!(
            resolve_core_send_timeout(None, Some(&missing)).unwrap(),
            Duration::from_secs(75)
        );
        assert_eq!(
            reconcile_wait_for_config(Some(&missing)).unwrap(),
            Duration::from_secs(65)
        );
        assert_eq!(
            reconcile_wait_for_config(None).unwrap(),
            Duration::from_secs(65)
        );

        // Long valid draft_wait (7200s) must not be silently truncated to 3600s.
        let cfg = dir.path().join("config.toml");
        fs::write(&cfg, "draft_wait = 7200\nnotes = false\n").unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)).unwrap(),
            Duration::from_secs(7215)
        );
        assert_eq!(
            reconcile_wait_for_config(Some(&cfg)).unwrap(),
            Duration::from_secs(7205)
        );

        // Large valid config (> 64 KiB of comments) must still be parsed accurately.
        let mut commented = "# comment line padding\n".repeat(4000);
        commented.push_str("draft_wait = 120\n");
        assert!(commented.len() > 64 * 1024);
        fs::write(&cfg, commented).unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)).unwrap(),
            Duration::from_secs(135)
        );
        assert_eq!(
            reconcile_wait_for_config(Some(&cfg)).unwrap(),
            Duration::from_secs(125)
        );

        fs::write(&cfg, "notes = false\n").unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)).unwrap(),
            Duration::from_secs(75)
        );

        fs::write(&cfg, "draft_wait = 5.5\n").unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)).unwrap(),
            Duration::from_secs(75)
        );
        assert_eq!(
            resolve_core_send_timeout(Some("250"), Some(&cfg)).unwrap(),
            Duration::from_millis(250)
        );
        assert_eq!(
            resolve_core_send_timeout(Some("0"), Some(&cfg)).unwrap(),
            Duration::from_secs(75)
        );
        assert_eq!(
            resolve_core_send_timeout(Some("invalid"), Some(&cfg)).unwrap(),
            Duration::from_secs(75)
        );
    }

    #[test]
    fn draft_wait_parser_handles_edge_values_and_fails_closed_on_bad_config() {
        assert_eq!(
            parse_draft_wait_toml("draft_wait = -5").unwrap(),
            Duration::ZERO
        );
        assert_eq!(
            parse_draft_wait_toml("draft_wait = -1.5").unwrap(),
            Duration::ZERO
        );
        assert_eq!(
            parse_draft_wait_toml("draft_wait = 7200").unwrap(),
            Duration::from_secs(7200)
        );
        assert_eq!(
            parse_draft_wait_toml("draft_wait = 12.5").unwrap(),
            Duration::from_millis(12_500)
        );
        assert!(parse_draft_wait_toml("draft_wait = 1e30").is_err());
        assert!(parse_draft_wait_toml("draft_wait = nan").is_err());
        assert!(parse_draft_wait_toml("draft_wait = \"60\"").is_err());
        assert!(parse_draft_wait_toml("not toml = [").is_err());
        assert_eq!(
            herdr_core_config_path_from(Some(OsStr::new("/xdg")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/xdg/herdr-core/config.toml"))
        );
        assert_eq!(
            herdr_core_config_path_from(Some(OsStr::new("relative")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/herdr-core/config.toml"))
        );
        assert_eq!(herdr_core_config_path_from(None, None), None);
        // Non-regular config (directory) must fail closed for BOTH send and reconcile.
        let rec_dir_err = reconcile_wait_for_config(Some(Path::new("/tmp")))
            .unwrap_err()
            .to_string();
        assert!(
            !rec_dir_err.contains(CORE_SEND_TIMEOUT_ENV),
            "{rec_dir_err}"
        );
        assert!(
            rec_dir_err.contains("reconcile requires a readable, valid herdr-core/config.toml"),
            "{rec_dir_err}"
        );
        let dir_err = resolve_core_send_timeout(None, Some(Path::new("/tmp"))).unwrap_err();
        assert!(dir_err.is::<CoreTimeoutConfigError>(), "{dir_err}");
        assert!(dir_err.to_string().contains(CORE_SEND_TIMEOUT_ENV));
        // Oversized (> 4 MiB) and invalid TOML configs fail closed unless env override is set.
        let dir = tempfile::tempdir().unwrap();
        let huge = dir.path().join("huge.toml");
        fs::write(
            &huge,
            vec![b'#'; (MAX_HERDR_CORE_CONFIG_BYTES + 16) as usize],
        )
        .unwrap();
        let rec_huge_err = reconcile_wait_for_config(Some(&huge))
            .unwrap_err()
            .to_string();
        assert!(
            !rec_huge_err.contains(CORE_SEND_TIMEOUT_ENV),
            "{rec_huge_err}"
        );
        assert!(
            rec_huge_err.contains("reconcile requires a readable, valid herdr-core/config.toml"),
            "{rec_huge_err}"
        );
        let huge_err = resolve_core_send_timeout(None, Some(&huge)).unwrap_err();
        assert!(huge_err.is::<CoreTimeoutConfigError>(), "{huge_err}");
        assert!(huge_err.to_string().contains(CORE_SEND_TIMEOUT_ENV));
        assert_eq!(
            resolve_core_send_timeout(Some("900"), Some(&huge)).unwrap(),
            Duration::from_millis(900)
        );
        let bad = dir.path().join("bad.toml");
        fs::write(&bad, "draft_wait = \"bad\"\n").unwrap();
        let rec_bad_err = reconcile_wait_for_config(Some(&bad))
            .unwrap_err()
            .to_string();
        assert!(
            !rec_bad_err.contains(CORE_SEND_TIMEOUT_ENV),
            "{rec_bad_err}"
        );
        assert!(
            rec_bad_err.contains("reconcile requires a readable, valid herdr-core/config.toml"),
            "{rec_bad_err}"
        );
        let bad_err = resolve_core_send_timeout(None, Some(&bad)).unwrap_err();
        assert!(bad_err.is::<CoreTimeoutConfigError>(), "{bad_err}");
        assert!(bad_err.to_string().contains(CORE_SEND_TIMEOUT_ENV));
    }
}
