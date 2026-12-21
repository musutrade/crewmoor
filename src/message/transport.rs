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
/// Upper clamp for configured `herdr-core` `draft_wait` seconds to prevent overflow or runaway waits.
const MAX_HERDR_CORE_DRAFT_WAIT_SECS: u64 = 3600;
const MAX_HERDR_CORE_CONFIG_BYTES: u64 = 64 * 1024;
/// Maximum post-submit wait of a Hook forward (`SessionStart`, `Stop`, `SessionEnd`,
/// `PreInvocation`) for the Antigravity claim, further bounded by the shared forwarding
/// deadline (8s default) so recheck, revocation, unconfirmed note and native reply finish
/// inside the 10s outer Hook timeout.
const BOUNDED_CLAIM_WINDOW: Duration = Duration::from_secs(6);
/// Lifetime of an Antigravity ticket queued behind the receiver's working turn.
/// Aligned with settled ticket retention (24 h) so long turns do not drop valid
/// queued deliveries; `team stop` still revokes unclaimed tickets immediately.
const TICKET_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Deserialize)]
struct HerdrCoreConfig {
    draft_wait: Option<toml::Value>,
}

/// Read timeout for `Native` `herdr-core` `terminal.send` calls.
/// Honors `CREWMOOR_CORE_SEND_TIMEOUT_MS` when positive; otherwise covers at least
/// `max(60s, herdr-core draft_wait) + 15s` (>= 75s) so normal `draft_wait` queuing
/// does not disconnect early and cancel delivery.
pub fn core_send_timeout() -> Duration {
    let raw = std::env::var(CORE_SEND_TIMEOUT_ENV).ok();
    let config = herdr_core_config_path();
    resolve_core_send_timeout(raw.as_deref(), config.as_deref())
}

/// Minimum age a core Antigravity `.pending` ticket must reach before orphan reconciliation
/// may assume any `herdr-core` `draft_wait` hold has elapsed (`>= 65s`).
pub(crate) fn core_reconcile_wait() -> Duration {
    reconcile_wait_for_config(herdr_core_config_path().as_deref())
}

fn resolve_core_send_timeout(raw_env: Option<&str>, config_path: Option<&Path>) -> Duration {
    if let Some(override_timeout) = parse_timeout_env(raw_env) {
        return override_timeout;
    }
    effective_draft_wait(config_path).saturating_add(CORE_SEND_MARGIN)
}

fn reconcile_wait_for_config(config_path: Option<&Path>) -> Duration {
    effective_draft_wait(config_path).saturating_add(CORE_RECONCILE_QUIET_MARGIN)
}

fn effective_draft_wait(config_path: Option<&Path>) -> Duration {
    read_herdr_core_draft_wait(config_path).max(DEFAULT_HERDR_CORE_DRAFT_WAIT)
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

fn read_herdr_core_draft_wait(path: Option<&Path>) -> Duration {
    path.and_then(read_regular_config_text)
        .and_then(|text| parse_draft_wait_toml(&text))
        .unwrap_or(DEFAULT_HERDR_CORE_DRAFT_WAIT)
}

fn read_regular_config_text(path: &Path) -> Option<String> {
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let bytes =
        crate::fs_util::read_bounded(file, MAX_HERDR_CORE_CONFIG_BYTES, "herdr-core").ok()?;
    String::from_utf8(bytes).ok()
}

fn parse_draft_wait_toml(text: &str) -> Option<Duration> {
    let parsed: HerdrCoreConfig = toml::from_str(text).ok()?;
    parse_draft_wait_value(parsed.draft_wait.as_ref()?)
}

fn parse_draft_wait_value(value: &toml::Value) -> Option<Duration> {
    match value {
        toml::Value::Integer(secs) => Some(Duration::from_secs(
            u64::try_from(*secs)
                .unwrap_or(0)
                .min(MAX_HERDR_CORE_DRAFT_WAIT_SECS),
        )),
        toml::Value::Float(secs) => parse_draft_wait_float(*secs),
        _ => None,
    }
}

fn parse_draft_wait_float(secs: f64) -> Option<Duration> {
    if !secs.is_finite() {
        return None;
    }
    let clamped = secs.clamp(0.0, MAX_HERDR_CORE_DRAFT_WAIT_SECS as f64);
    Duration::try_from_secs_f64(clamped).ok()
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
        call_within(config, args, native_call_limit(config, args))
    }
}
fn native_call_limit(config: &Config, args: &[String]) -> Duration {
    if is_core_send(config, args) {
        return core_send_timeout();
    }
    DEFAULT_NATIVE_TIMEOUT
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
            resolve_core_send_timeout(None, Some(&missing)),
            Duration::from_secs(75)
        );
        assert_eq!(
            reconcile_wait_for_config(Some(&missing)),
            Duration::from_secs(65)
        );

        let cfg = dir.path().join("config.toml");
        fs::write(&cfg, "draft_wait = 90\nnotes = false\n").unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)),
            Duration::from_secs(105)
        );
        assert_eq!(
            reconcile_wait_for_config(Some(&cfg)),
            Duration::from_secs(95)
        );

        fs::write(&cfg, "draft_wait = 5.5\n").unwrap();
        assert_eq!(
            resolve_core_send_timeout(None, Some(&cfg)),
            Duration::from_secs(75)
        );
        assert_eq!(
            resolve_core_send_timeout(Some("250"), Some(&cfg)),
            Duration::from_millis(250)
        );
        assert_eq!(
            resolve_core_send_timeout(Some("0"), Some(&cfg)),
            Duration::from_secs(75)
        );
        assert_eq!(
            resolve_core_send_timeout(Some("invalid"), Some(&cfg)),
            Duration::from_secs(75)
        );
    }

    #[test]
    fn draft_wait_parser_handles_edge_values_and_config_paths() {
        assert_eq!(
            parse_draft_wait_toml("draft_wait = -5"),
            Some(Duration::ZERO)
        );
        assert_eq!(
            parse_draft_wait_toml("draft_wait = 999999"),
            Some(Duration::from_secs(MAX_HERDR_CORE_DRAFT_WAIT_SECS))
        );
        assert_eq!(
            parse_draft_wait_toml("draft_wait = 12.5"),
            Some(Duration::from_millis(12_500))
        );
        assert_eq!(parse_draft_wait_toml("draft_wait = nan"), None);
        assert_eq!(parse_draft_wait_toml("draft_wait = \"60\""), None);
        assert_eq!(parse_draft_wait_toml("not toml = ["), None);
        assert_eq!(
            herdr_core_config_path_from(Some(OsStr::new("/xdg")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/xdg/herdr-core/config.toml"))
        );
        assert_eq!(
            herdr_core_config_path_from(Some(OsStr::new("relative")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/herdr-core/config.toml"))
        );
        assert_eq!(herdr_core_config_path_from(None, None), None);
        assert!(read_regular_config_text(Path::new("/tmp")).is_none());
    }
}
