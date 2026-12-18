use crate::{Result, config::AgentKind};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Evidence {
    Synthetic,
    Native,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub team: String,
    pub role: String,
    pub task: String,
    pub cwd: PathBuf,
    pub agent: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    pub evidence: Evidence,
    pub native_session_id: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Context {
    pub instance: String,
    pub registration: Registration,
}
impl Registration {
    fn validate(&mut self) -> Result<()> {
        self.validate_fields()?;
        crate::config::absolute(&self.cwd)?;
        self.cwd = self.cwd.canonicalize()?;
        Ok(())
    }
    fn validate_fields(&self) -> Result<()> {
        crate::config::name(&self.team)?;
        crate::config::name(&self.role)?;
        identifier(&self.task)?;
        optional_identifier(self.agent_version.as_deref())?;
        optional_identifier(self.native_session_id.as_deref())
    }
}
fn optional_identifier(value: Option<&str>) -> Result<()> {
    if let Some(value) = value {
        identifier(value)?;
    }
    Ok(())
}
pub fn identifier(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err("invalid feedback identifier".into());
    }
    Ok(())
}
pub fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    Ok(())
}
pub fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::fs_util::write_new_atomic(path, bytes)
}
pub fn register(registry: &Path, mut registration: Registration) -> Result<Context> {
    crate::config::absolute(registry)?;
    registration.validate()?;
    let context = Context {
        instance: uuid::Uuid::new_v4().simple().to_string(),
        registration,
    };
    let directory = instance_dir(registry, &context.instance)?;
    private_dir(&directory)?;
    write_new(
        &directory.join("context.json"),
        &serde_json::to_vec_pretty(&context)?,
    )?;
    Ok(context)
}
pub fn instance_dir(registry: &Path, instance: &str) -> Result<PathBuf> {
    if uuid::Uuid::parse_str(instance)?.simple().to_string() != instance {
        return Err("invalid CrewMoor instance identifier".into());
    }
    Ok(registry.join("instances").join(instance))
}
pub fn load(registry: &Path, instance: &str) -> Result<Context> {
    let path = instance_dir(registry, instance)?.join("context.json");
    let context: Context = serde_json::from_slice(&fs::read(path)?)?;
    if context.instance != instance {
        return Err("feedback context changed".into());
    }
    Ok(context)
}
/// An unassociated Agent is outside journal scope, before native input is parsed.
pub(crate) fn load_for_agent(
    registry: &Path,
    instance: &str,
    agent: &AgentKind,
) -> Result<Context> {
    let context = load(registry, instance)?;
    if context.registration.agent != *agent {
        return Err("unassociated Agent kind".into());
    }
    Ok(context)
}

#[derive(Debug, Deserialize, Serialize)]
pub struct BindingRef {
    pub binding: PathBuf,
}
/// Worker side: the binding its Hook callback forwards through. Never overwritten.
pub fn write_binding_ref(registry: &Path, instance: &str, binding: &Path) -> Result<()> {
    let dir = instance_dir(registry, instance)?;
    write_new(
        &dir.join("binding-ref.json"),
        &serde_json::to_vec(&BindingRef {
            binding: binding.to_path_buf(),
        })?,
    )
}
pub fn remove_binding_ref(registry: &Path, instance: &str) -> Result<()> {
    let dir = instance_dir(registry, instance)?;
    fs::remove_file(dir.join("binding-ref.json"))?;
    Ok(())
}
pub fn load_binding_ref(registry: &Path, instance: &str) -> Result<Option<BindingRef>> {
    let dir = instance_dir(registry, instance)?;
    match fs::read(dir.join("binding-ref.json")) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
