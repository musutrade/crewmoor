//! Private facts of this launch, separate from public binding and receipts.
use super::api::Api;
use crate::{
    Result,
    feedback::{Context, model},
    process::{self, Identity},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub instance: String,
    pub session_id: String,
    pub url: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub launcher: Identity,
    pub server: Identity,
    pub tui: Identity,
}

pub fn path(registry: &Path, instance: &str) -> Result<PathBuf> {
    Ok(model::instance_dir(registry, instance)?.join("opencode-endpoint.json"))
}

pub fn load(registry: &Path, context: &Context) -> Result<Endpoint> {
    let bytes = private_file(registry, context)?;
    let endpoint: Endpoint = serde_json::from_slice(&bytes)?;
    endpoint.check_context(registry, context)?;
    Ok(endpoint)
}
fn private_file(registry: &Path, context: &Context) -> Result<Vec<u8>> {
    let path = path(registry, &context.instance)?;
    let metadata = fs::symlink_metadata(&path)?;
    let owner = fs::metadata(model::instance_dir(registry, &context.instance)?)?;
    if !metadata.is_file() || metadata.mode() & 0o777 != 0o600 || metadata.uid() != owner.uid() {
        return Err("private OpenCode endpoint type/permissions/owner differs".into());
    }
    Ok(fs::read(path)?)
}

impl Endpoint {
    fn check_context(&self, registry: &Path, context: &Context) -> Result<()> {
        let session = crate::feedback::registered_session(registry, context)?;
        if self.instance != context.instance || Some(&self.session_id) != session.as_ref() {
            return Err("private OpenCode endpoint instance/session differs".into());
        }
        if context.registration.agent != crate::config::AgentKind::OpenCode {
            return Err("endpoint context is not OpenCode".into());
        }
        Ok(())
    }

    pub fn api(&self, timeout: Duration) -> Result<Api> {
        Api::new(&self.url, &self.password, timeout)
    }

    pub fn verify(&self, timeout: Duration) -> Result<Value> {
        let deadline = Instant::now() + timeout;
        self.verify_processes()?;
        self.verify_server(deadline)?;
        self.api_before(deadline)?.session(&self.session_id)
    }

    fn verify_processes(&self) -> Result<()> {
        for (subject, identity) in [
            ("opencode-launcher", &self.launcher),
            ("opencode-server", &self.server),
            ("opencode-tui", &self.tui),
        ] {
            process::same_as(subject, identity)?;
        }
        Ok(())
    }

    fn verify_server(&self, deadline: Instant) -> Result<()> {
        let info = self.api_before(deadline)?.get("/api/info")?;
        if info["pid"].as_u64() != Some(u64::from(self.server.pid)) {
            return Err("private OpenCode server PID differs".into());
        }
        if let Some(actual) = self.version_changed(&info) {
            eprintln!(
                "CrewMoor diagnostic: OpenCode server reported version changed (recorded {:?}, current {:?})",
                self.version, actual
            );
        }
        Ok(())
    }

    pub fn version_changed(&self, info: &Value) -> Option<Option<String>> {
        let actual = reported_version(info);
        (actual != self.version).then_some(actual)
    }

    fn api_before(&self, deadline: Instant) -> Result<Api> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("private OpenCode endpoint verification timeout exhausted".into());
        }
        self.api(left)
    }

    pub fn save(&self, registry: &Path) -> Result<()> {
        model::write_new(&path(registry, &self.instance)?, &serde_json::to_vec(self)?)
    }

    pub fn confirm_exit(&self) -> Result<()> {
        for identity in [&self.tui, &self.launcher, &self.server] {
            process::wait_exited_within(identity, Duration::from_secs(8))?;
        }
        Ok(())
    }
}

/// Safely read the optional diagnostic version field from `/api/info`.
pub(crate) fn reported_version(info: &Value) -> Option<String> {
    let text = info.get("version").and_then(Value::as_str)?.trim();
    model::identifier(text).ok()?;
    Some(text.into())
}
