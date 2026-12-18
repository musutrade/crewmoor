use super::Config;
use crate::{Result, config::Runtime, failure::NativeFailure};
use serde_json::Value;
use std::time::{Duration, Instant};

/// A native call refused before any CLI process was started; nothing was submitted.
#[derive(Debug)]
pub struct NotStarted;
impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("native call budget exhausted; call not started")
    }
}
impl std::error::Error for NotStarted {}
/// Maximum post-submit wait of a Hook forward (`SessionStart`, `Stop`, `SessionEnd`,
/// `PreInvocation`) for the Antigravity claim, further bounded by the shared forwarding
/// deadline (8s default) so recheck, revocation, unconfirmed note and native reply finish
/// inside the 10s outer Hook timeout.
const BOUNDED_CLAIM_WINDOW: Duration = Duration::from_secs(6);
/// Lifetime of an Antigravity ticket queued behind the receiver's working turn.
/// Aligned with settled ticket retention (24 h) so long turns do not drop valid
/// queued deliveries; `team stop` still revokes unclaimed tickets immediately.
const TICKET_TTL: Duration = Duration::from_secs(24 * 60 * 60);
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
        call_within(config, args, Duration::from_secs(10))
    }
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
