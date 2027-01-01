//! Explicit controller-owned bindings. Native tool calls only read this store.

use crate::{
    Policy, Result, authority, hook,
    policy_kernel::{SessionAdmission, SessionAdmissionFacts, SessionHost},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Verifier {
    pub argv: Vec<String>,
    pub context: PathBuf,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub scope: String,
    pub session: String,
    pub directory: PathBuf,
    pub workspace: Option<String>,
    #[serde(deserialize_with = "required_option")]
    pub rules: Option<PathBuf>,
    pub verifier: Option<Verifier>,
    #[serde(deserialize_with = "required_option")]
    pub policy: Option<Policy>,
    pub revision: u64,
    pub ended: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    scope: String,
    session: String,
    directory: PathBuf,
    workspace: Option<String>,
    #[serde(deserialize_with = "required_option")]
    rules: Option<PathBuf>,
    verifier: Option<Verifier>,
    expected_revision: Option<u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    scope: String,
    session: String,
    expected_revision: Option<u64>,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Store {
    bindings: BTreeMap<String, Binding>,
}
fn required_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}
fn key(host: &str, scope: &str, session: &str) -> Result<String> {
    crate::nonblank(scope)?;
    crate::nonblank(session)?;
    Ok(serde_json::to_string(&(host, scope, session))?)
}
fn read(root: &Path) -> Result<Store> {
    crate::absolute(root)?;
    let file = match File::open(root.join("bindings.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(1_048_577).read_to_end(&mut bytes)?;
    let text = std::str::from_utf8(&bytes)?;
    crate::bounded_source(text)?;
    Ok(serde_json::from_str(text)?)
}
pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::absolute(path)?;
    let mode = existing_mode(path)?;
    let parent = path.parent().ok_or("atomic destination has no parent")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}
fn existing_mode(path: &Path) -> Result<u32> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(
                    "atomic destination must be a regular file; symlinks are forbidden".into(),
                );
            }
            Ok((meta.permissions().mode() & 0o644) | 0o600)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0o600),
        Err(error) => Err(error.into()),
    }
}
fn mutate(root: &Path, operation: impl FnOnce(&mut Store) -> Result<Value>) -> Result<Value> {
    crate::absolute(root)?;
    ensure_private_dir(root)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join("bindings.lock"))?;
    let _ = lock.set_permissions(fs::Permissions::from_mode(0o600));
    lock.lock()?;
    let mut store = read(root)?;
    let result = operation(&mut store)?;
    publish(root, &store)?;
    Ok(result)
}
fn ensure_private_dir(root: &Path) -> Result<()> {
    let existed = root.exists();
    fs::create_dir_all(root)?;
    if !existed {
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
fn publish(root: &Path, store: &Store) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(store)?;
    crate::bounded_source(std::str::from_utf8(&bytes)?)?;
    atomic(&root.join("bindings.json"), &bytes)
}
pub fn control(mode: &str, root: &Path, input: Value) -> Result<Value> {
    let (host, mode) = match mode.strip_prefix("codex-") {
        Some(mode) => ("codex", mode),
        None => ("opencode", mode),
    };
    match mode {
        "session-bind" | "session-update" => select(host, root, input, mode == "session-update"),
        "session-end" => end(host, root, serde_json::from_value(input)?),
        "session-show" => show(host, root, serde_json::from_value(input)?),
        _ => Err("unknown session control operation".into()),
    }
}
fn select(host: &str, root: &Path, input: Value, updating: bool) -> Result<Value> {
    let selection: Selection = serde_json::from_value(input)?;
    if host == "codex" && selection.workspace.is_some() {
        return Err("Codex binding uses native tree/caller IDs, not a workspace claim".into());
    }
    let binding = prepare(&selection)?;
    let identity = key(host, &selection.scope, &selection.session)?;
    mutate(root, |store| {
        let revision = next_revision(
            store.bindings.get(&identity),
            selection.expected_revision,
            updating,
        )?;
        let binding = Binding {
            revision,
            ..binding
        };
        store.bindings.insert(identity, binding);
        Ok(json!({"revision":revision}))
    })
}
fn prepare(selection: &Selection) -> Result<Binding> {
    crate::absolute(&selection.directory)?;
    let policy = selection.rules.as_deref().map(hook::load).transpose()?;
    if let Some(policy) = &policy {
        policy.validate()?;
    }
    if let Some(verifier) = &selection.verifier {
        verifier.validate()?;
    }
    Ok(Binding {
        scope: selection.scope.clone(),
        session: selection.session.clone(),
        directory: selection.directory.clone(),
        workspace: selection.workspace.clone(),
        rules: selection.rules.clone(),
        verifier: selection.verifier.clone(),
        policy,
        revision: 1,
        ended: false,
    })
}
fn next_revision(current: Option<&Binding>, expected: Option<u64>, updating: bool) -> Result<u64> {
    if !updating {
        if current.is_some() || expected.is_some() {
            return Err(
                "session already bound or unexpected revision; binding was not replaced".into(),
            );
        }
        return Ok(1);
    }
    let current = current.ok_or("cannot update an unbound session")?;
    if current.ended || expected != Some(current.revision) {
        return Err("session ended or revision conflict; previous binding retained".into());
    }
    Ok(current
        .revision
        .checked_add(1)
        .ok_or("revision exhausted")?)
}
fn end(host: &str, root: &Path, identity: Identity) -> Result<Value> {
    let key = key(host, &identity.scope, &identity.session)?;
    mutate(root, |store| {
        let current = store.bindings.get_mut(&key).ok_or("session is unbound")?;
        current.revision = next_revision(Some(current), identity.expected_revision, true)?;
        current.ended = true;
        current.policy = None;
        current.verifier = None;
        Ok(json!({"revision":current.revision,"ended":true}))
    })
}
fn show(host: &str, root: &Path, identity: Identity) -> Result<Value> {
    let store = read(root)?;
    let binding = store
        .bindings
        .get(&key(host, &identity.scope, &identity.session)?)
        .ok_or("session is unbound")?;
    Ok(json!({
        "scope": binding.scope,
        "session": binding.session,
        "directory": binding.directory,
        "revision": binding.revision,
        "ended": binding.ended,
        "rules": binding.rules,
        "verifier": binding.verifier,
        "policy": binding.policy,
    }))
}
pub fn resolve(root: &Path, scope: &str, event: &Value) -> Result<Binding> {
    let session = event["sessionID"]
        .as_str()
        .ok_or("native calling session missing")?;
    let store = read(root)?;
    let identity = key("opencode", scope, session)?;
    let binding = store.bindings.get(&identity);
    if let Some(binding) = binding {
        validate_store_key(&identity, binding)?;
    }
    let facts = opencode_facts(binding, event);
    let admission = authority::decide_session_admission(facts)?;
    apply_opencode_admission(admission, binding)
}
fn opencode_facts(binding: Option<&Binding>, event: &Value) -> SessionAdmissionFacts {
    let Some(b) = binding else {
        return SessionAdmissionFacts {
            host: SessionHost::OpenCode,
            store_has_codex_bindings: false,
            binding_found: false,
            binding_ended: false,
            directory_matches: false,
            workspace_matches: false,
            cross_tree_or_inherited: false,
            has_agent_id: false,
            has_rules: false,
            has_policy: false,
            has_unsupported_workspace: false,
        };
    };
    SessionAdmissionFacts {
        host: SessionHost::OpenCode,
        store_has_codex_bindings: false,
        binding_found: true,
        binding_ended: b.ended,
        directory_matches: b.directory.is_absolute()
            && event["directory"].as_str() == b.directory.to_str(),
        workspace_matches: event["workspace"].as_str() == b.workspace.as_deref(),
        cross_tree_or_inherited: false,
        has_agent_id: false,
        has_rules: b.rules.is_some(),
        has_policy: b.policy.is_some(),
        has_unsupported_workspace: false,
    }
}
fn apply_opencode_admission(
    admission: SessionAdmission,
    binding: Option<&Binding>,
) -> Result<Binding> {
    match admission {
        SessionAdmission::AllowUnrestricted | SessionAdmission::EvaluatePolicy => Ok(binding
            .ok_or("native session is unbound")?
            .clone()),
        SessionAdmission::DenyEnded => {
            Err("native session binding has ended; start a new bound session".into())
        }
        SessionAdmission::DenyLocationMismatch => {
            Err("native session directory or workspace differs from bound location".into())
        }
        SessionAdmission::DenyCorruptBinding => {
            Err("stored OpenCode rule selection and policy snapshot are incomplete".into())
        }
        _ => Err(
            "native session is unbound; trusted controller must bind this exact session; no parent inheritance"
                .into(),
        ),
    }
}
impl Verifier {
    fn validate(&self) -> Result<()> {
        let program = self
            .argv
            .first()
            .ok_or("context verifier command is empty")?;
        crate::absolute(Path::new(program))?;
        crate::absolute(&self.context)?;
        Ok(())
    }
    pub(crate) fn check_mode(&self, event: &Value, budget: u64, bridge: bool) -> Result<String> {
        self.validate()?;
        let mut command = std::process::Command::new(&self.argv[0]);
        command
            .args(&self.argv[1..])
            .envs(&self.env)
            .env(hook::CONTEXT_ENV, &self.context);
        let result = hook::execute(
            command,
            &json!({"bridge":bridge,"input":event}),
            budget.min(1_000),
        )?;
        Ok(result["context"]
            .as_str()
            .ok_or("context verifier response missing")?
            .into())
    }
}

pub(crate) struct CodexBindings(Store);
impl CodexBindings {
    pub(crate) fn load(root: &Path) -> Result<Self> {
        let store = read(root)?;
        for (identity, binding) in &store.bindings {
            validate_store_key(identity, binding)?;
        }
        Ok(Self(store))
    }
    pub(crate) fn is_empty(&self) -> bool {
        !self
            .0
            .bindings
            .keys()
            .any(|key| key.starts_with("[\"codex\","))
    }
    pub(crate) fn resolve(&self, event: &Value) -> Result<Option<Binding>> {
        let (tree, caller, event_has_agent_id) = codex_caller(event)?;
        let binding = self.0.bindings.get(&key("codex", tree, caller)?);
        let in_tree = binding.is_none() && self.contains_tree(tree)?;
        let facts = codex_facts(!self.is_empty(), binding, in_tree, event_has_agent_id);
        let admission = authority::decide_session_admission(facts)?;
        apply_codex_admission(admission, binding)
    }
    fn contains_tree(&self, tree: &str) -> Result<bool> {
        for (identity, binding) in &self.0.bindings {
            if binding.scope == tree && *identity == key("codex", tree, &binding.session)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
fn codex_facts(
    has_bindings: bool,
    binding: Option<&Binding>,
    in_tree: bool,
    event_has_agent_id: bool,
) -> SessionAdmissionFacts {
    let Some(b) = binding else {
        return SessionAdmissionFacts {
            host: SessionHost::Codex,
            store_has_codex_bindings: has_bindings,
            binding_found: false,
            binding_ended: false,
            directory_matches: true,
            workspace_matches: true,
            cross_tree_or_inherited: in_tree,
            has_agent_id: false,
            has_rules: false,
            has_policy: false,
            has_unsupported_workspace: false,
        };
    };
    SessionAdmissionFacts {
        host: SessionHost::Codex,
        store_has_codex_bindings: has_bindings,
        binding_found: true,
        binding_ended: b.ended,
        directory_matches: b.directory.is_absolute(),
        workspace_matches: true,
        cross_tree_or_inherited: false,
        has_agent_id: event_has_agent_id && b.verifier.is_some(),
        has_rules: b.rules.is_some(),
        has_policy: b.policy.is_some(),
        has_unsupported_workspace: b.workspace.is_some(),
    }
}
fn apply_codex_admission(
    admission: SessionAdmission,
    binding: Option<&Binding>,
) -> Result<Option<Binding>> {
    match admission {
        SessionAdmission::SkipUnselected => Ok(None),
        SessionAdmission::AllowUnrestricted | SessionAdmission::EvaluatePolicy => Ok(binding.cloned()),
        SessionAdmission::DenyEnded => {
            Err("native Codex binding has ended; start and bind a new native session".into())
        }
        SessionAdmission::DenyCrossTree => Err(
            "native Codex caller is unbound in a selected tree; bind this exact caller; no parent or sibling inheritance"
                .into(),
        ),
        SessionAdmission::DenySubagent => {
            Err("native Codex child caller is not allowed on a root role binding".into())
        }
        _ => Err(
            "stored Codex rule selection, directory, workspace or policy snapshot is invalid".into(),
        ),
    }
}
fn codex_caller(event: &Value) -> Result<(&str, &str, bool)> {
    if event["hook_event_name"] != "PreToolUse" {
        return Err("expected native Codex PreToolUse input".into());
    }
    let tree = event["session_id"]
        .as_str()
        .ok_or("native Codex session tree missing")?;
    let (caller, has_agent_id) = match event.get("agent_id") {
        None | Some(Value::Null) => (tree, false),
        Some(value) => (
            value
                .as_str()
                .ok_or("native Codex caller ID must be text")?,
            true,
        ),
    };
    crate::nonblank(tree)?;
    crate::nonblank(caller)?;
    Ok((tree, caller, has_agent_id))
}
fn validate_store_key(identity: &str, binding: &Binding) -> Result<()> {
    let (host, _, _): (String, String, String) = serde_json::from_str(identity)?;
    if !matches!(host.as_str(), "codex" | "opencode")
        || identity != key(&host, &binding.scope, &binding.session)?
    {
        return Err("stored session binding key is invalid or inconsistent".into());
    }
    Ok(())
}
