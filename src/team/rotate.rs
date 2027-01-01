//! Controlled worker session rotation (`crewmoor team rotate TEAM_DIR WORKER_ROLE`).
//!
//! Stops only the specified owned worker, archives its generation artifacts under
//! `roles/<worker>/rotations/<seq>/` (preserving historical feedback instances untouched),
//! and launches a clean new native session reusing `team.json` configuration and the
//! dispatcher's shared workspace/project placement. Never rotates the dispatcher, never
//! auto-retries on uncertain stop/start outcomes, and never injects resume/fork history.
use super::{
    Clock, Role, Team, bind, context, launch_root, load, model::Shared, new_dir, prompt, role_dir,
    start, stop,
};
use crate::{
    Result,
    config::Config,
    feedback::{self, Context, model},
    record::{Phase, Record},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const ROTATE_USAGE: &str = "usage: crewmoor team rotate TEAM_DIR WORKER [--compact|--json]";
const OPTIONAL_ROLE_FILES: &[&str] = &[
    "binding.json",
    "binding.json.receipts.jsonl",
    "binding.json.receipts.lock",
    "initial-prompt.sent",
    "tool-policy.json",
    "tool-policy-claude-settings.json",
    "allow-rules.audit.jsonl",
    "allow-rules.scoped.json",
];

struct RotateOptions {
    prompt_delay: Duration,
    observed: Option<Option<String>>,
}

struct Ops<'a, O, L, S> {
    operate: &'a mut O,
    launch: &'a mut L,
    send_prompt: &'a mut S,
}

struct Prepared {
    team: Team,
    spec: Role,
    shared: Shared,
    old_instance: String,
    old_session: Option<String>,
    old_handle: Option<String>,
    owner_binding_path: PathBuf,
    owner_binding_snapshot: Option<Vec<u8>>,
    seq: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputFormat {
    Json,
    Compact,
}

/// Rotate one launched worker role with zero Antigravity prompt delay.
pub fn rotate(
    dir: &Path,
    worker: &str,
    operate: &mut impl FnMut(&Path) -> Result<Record>,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<Value> {
    let mut clock = Clock {
        now: Instant::now,
        pause: |_| {},
    };
    rotate_with_pacing(
        dir,
        worker,
        Duration::ZERO,
        &mut clock,
        operate,
        launch,
        &mut |_, _| Ok(()),
    )
}

/// Rotate one launched worker role with optional deferred Antigravity `initial_prompt`.
pub fn rotate_with_pacing<N, P>(
    dir: &Path,
    worker: &str,
    prompt_delay: Duration,
    clock: &mut Clock<N, P>,
    operate: &mut impl FnMut(&Path) -> Result<Record>,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
    send_prompt: &mut impl FnMut(&Record, &str) -> Result<()>,
) -> Result<Value>
where
    N: FnMut() -> Instant,
    P: FnMut(Duration),
{
    let options = RotateOptions {
        prompt_delay,
        observed: None,
    };
    let mut ops = Ops {
        operate,
        launch,
        send_prompt,
    };
    rotate_with_options(dir, worker, options, clock, &mut ops)
}

fn rotate_with_options<N, P, O, L, S>(
    dir: &Path,
    worker: &str,
    options: RotateOptions,
    clock: &mut Clock<N, P>,
    ops: &mut Ops<'_, O, L, S>,
) -> Result<Value>
where
    N: FnMut() -> Instant,
    P: FnMut(Duration),
    O: FnMut(&Path) -> Result<Record>,
    L: FnMut(Config, &Path) -> Result<Record>,
    S: FnMut(&Record, &str) -> Result<()>,
{
    let (team, spec) = load_worker_target(dir, worker)?;
    require_launched_pair(dir, &team.dispatcher, worker)?;
    let _lock = crate::record::Lock::take(&role_dir(dir, worker))?;
    execute_locked_rotation(dir, team, spec, options, clock, ops)
}

fn execute_locked_rotation<N, P, O, L, S>(
    dir: &Path,
    team: Team,
    spec: Role,
    options: RotateOptions,
    clock: &mut Clock<N, P>,
    ops: &mut Ops<'_, O, L, S>,
) -> Result<Value>
where
    N: FnMut() -> Instant,
    P: FnMut(Duration),
    O: FnMut(&Path) -> Result<Record>,
    L: FnMut(Config, &Path) -> Result<Record>,
    S: FnMut(&Record, &str) -> Result<()>,
{
    let prep = prepare_rotation(team, spec, dir)?;
    let stop_result = stop_old_worker(&prep, dir, ops.operate)?;
    let archive_dir = archive_generation(dir, &prep)?;
    let _ = super::allow_rule::converge_on_rotate(dir, &prep.team, &prep.spec.role, &archive_dir)?;
    let observed = resolve_observed(&prep.spec, options.observed);
    let (result, record) = launch_replacement(
        dir,
        &prep,
        &archive_dir,
        stop_result,
        options.prompt_delay,
        observed,
        ops.launch,
    )?;
    finish_deferred_prompt(
        dir,
        &prep.spec,
        result,
        record,
        options.prompt_delay,
        clock,
        ops.send_prompt,
    )
}

fn load_worker_target(dir: &Path, worker: &str) -> Result<(Team, Role)> {
    crate::config::absolute(dir)?;
    let team = load(dir)?;
    if worker == team.dispatcher {
        return Err(
            "rotate a worker role, not the dispatcher; dispatcher rotation is out of scope".into(),
        );
    }
    let spec = team.role(worker)?.clone();
    Ok((team, spec))
}

fn require_launched_pair(dir: &Path, dispatcher: &str, worker: &str) -> Result<()> {
    require_launched_role(dir, dispatcher, "dispatcher")?;
    require_launched_role(dir, worker, "worker")
}

fn require_launched_role(dir: &Path, role: &str, label: &str) -> Result<()> {
    let has_record = launch_root(dir, role).join("record.json").is_file();
    let has_context = role_dir(dir, role).join("context.json").is_file();
    if !has_record || !has_context {
        return Err(format!("{label} role {role} has not been launched; refusing rotation").into());
    }
    Ok(())
}

fn prepare_rotation(team: Team, spec: Role, dir: &Path) -> Result<Prepared> {
    let (shared, old_record, old_context) = load_rotation_peers(&team, &spec, dir)?;
    validate_worker_launch(&team, &spec, dir, &shared)?;
    capture_rotation_state(team, spec, dir, shared, old_record, old_context)
}

fn load_rotation_peers(team: &Team, spec: &Role, dir: &Path) -> Result<(Shared, Record, Context)> {
    let (team_socket, socket_inode) = resolve_team_socket(team)?;
    let dispatcher = load_live_dispatcher(team, dir, &team_socket, socket_inode)?;
    let shared = team.shared(&dispatcher)?;
    let (old_record, old_context) =
        load_verified_worker(team, spec, dir, &team_socket, socket_inode)?;
    Ok((shared, old_record, old_context))
}

fn capture_rotation_state(
    team: Team,
    spec: Role,
    dir: &Path,
    shared: Shared,
    old_record: Record,
    old_context: Context,
) -> Result<Prepared> {
    let old_session = feedback::registered_session(&team.feedback_registry, &old_context)?;
    let owner_binding_path = old_record.binding_path();
    let owner_binding_snapshot = read_optional_bytes(&owner_binding_path)?;
    let seq = next_rotation_seq(&role_dir(dir, &spec.role).join("rotations"))?;
    Ok(Prepared {
        team,
        spec,
        shared,
        old_instance: old_context.instance,
        old_session,
        old_handle: old_record.handle,
        owner_binding_path,
        owner_binding_snapshot,
        seq,
    })
}

fn resolve_team_socket(team: &Team) -> Result<(PathBuf, u64)> {
    let (socket, _, _) = bind::endpoint(team)?;
    let canonical = socket.canonicalize()?;
    let inode = fs::metadata(&canonical)?.ino();
    Ok((canonical, inode))
}

fn load_live_dispatcher(
    team: &Team,
    dir: &Path,
    team_socket: &Path,
    socket_inode: u64,
) -> Result<Record> {
    let record = load_active_dispatcher_record(dir, &team.dispatcher)?;
    let ctx = context(dir, &team.dispatcher)?;
    let disp_spec = team.role(&team.dispatcher)?;
    verify_role_consistency(team, disp_spec, &record, &ctx, "dispatcher")?;
    verify_record_socket(&record, team_socket, socket_inode, "dispatcher")?;
    record.guard()?;
    Ok(record)
}

fn load_active_dispatcher_record(dir: &Path, dispatcher: &str) -> Result<Record> {
    let record = Record::load(&launch_root(dir, dispatcher))?;
    if record.phase != Phase::Observed || is_unconfirmed_launch(&record) {
        return Err("dispatcher is not active; refusing worker rotation".into());
    }
    Ok(record)
}

fn load_verified_worker(
    team: &Team,
    spec: &Role,
    dir: &Path,
    team_socket: &Path,
    socket_inode: u64,
) -> Result<(Record, Context)> {
    let record = load_rotatable_worker_record(dir, &spec.role)?;
    let ctx = context(dir, &spec.role)?;
    verify_worker_state(team, spec, &record, &ctx, team_socket, socket_inode)?;
    Ok((record, ctx))
}

fn load_rotatable_worker_record(dir: &Path, role: &str) -> Result<Record> {
    let record = Record::load(&launch_root(dir, role))?;
    check_worker_phase(&record, role)?;
    check_worker_launch_confirmed(&record, role)?;
    Ok(record)
}

fn check_worker_phase(record: &Record, role: &str) -> Result<()> {
    if is_uncertain_phase(record.phase) {
        return Err(format!(
            "worker role {role} is in an uncertain phase ({:?}); inspect read-only before rotating",
            record.phase
        )
        .into());
    }
    Ok(())
}

fn check_worker_launch_confirmed(record: &Record, role: &str) -> Result<()> {
    if !record.phase.is_stopped() && is_unconfirmed_launch(record) {
        return Err(format!(
            "worker role {role} has unconfirmed launch outcome (accepted={:?}, request_error={:?}); inspect read-only before rotating",
            record.accepted, record.request_error
        )
        .into());
    }
    Ok(())
}

fn is_unconfirmed_launch(record: &Record) -> bool {
    record.request_error.is_some() || record.accepted != Some(true)
}

fn verify_worker_state(
    team: &Team,
    spec: &Role,
    record: &Record,
    ctx: &Context,
    team_socket: &Path,
    socket_inode: u64,
) -> Result<()> {
    verify_role_consistency(team, spec, record, ctx, "worker")?;
    verify_record_socket(record, team_socket, socket_inode, "worker")?;
    guard_live_worker(record)
}

fn verify_role_consistency(
    team: &Team,
    spec: &Role,
    record: &Record,
    ctx: &Context,
    label: &str,
) -> Result<()> {
    verify_record_identity(team, spec, record)?;
    verify_role_context(team, spec, record, ctx, label)
}

fn guard_live_worker(record: &Record) -> Result<()> {
    if !record.phase.is_stopped() {
        record.guard()?;
    }
    Ok(())
}

fn is_uncertain_phase(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::UnknownOutcome | Phase::PartialStop | Phase::StopIntent | Phase::TargetRemoved
    )
}

fn verify_record_identity(team: &Team, spec: &Role, record: &Record) -> Result<()> {
    let actual = (
        record.config.team.as_str(),
        record.config.role.as_str(),
        &record.config.runtime,
        &record.config.agent,
        record.config.feedback_registry.as_deref(),
    );
    let expected = (
        team.team.as_str(),
        spec.role.as_str(),
        &team.runtime,
        &spec.agent,
        Some(team.feedback_registry.as_path()),
    );
    if actual != expected {
        return Err("launch record disagrees with team.json; refusing rotation".into());
    }
    Ok(())
}

fn verify_role_context(
    team: &Team,
    spec: &Role,
    record: &Record,
    ctx: &Context,
    label: &str,
) -> Result<()> {
    if record.config.feedback_instance.as_deref() != Some(ctx.instance.as_str()) {
        return Err(format!(
            "{label} launch record disagrees with role context.json; refusing rotation"
        )
        .into());
    }
    let registered = model::load(&team.feedback_registry, &ctx.instance)?;
    let actual = (
        &registered,
        ctx.registration.team.as_str(),
        ctx.registration.role.as_str(),
        &ctx.registration.agent,
    );
    let expected = (ctx, team.team.as_str(), spec.role.as_str(), &spec.agent);
    if actual != expected {
        return Err(format!(
            "{label} context disagrees with feedback registry or team.json; refusing rotation"
        )
        .into());
    }
    Ok(())
}

fn verify_record_socket(
    record: &Record,
    team_socket: &Path,
    socket_inode: u64,
    label: &str,
) -> Result<()> {
    let actual_socket = record.socket().canonicalize()?;
    if actual_socket != team_socket || record.socket_inode != Some(socket_inode) {
        return Err(format!("{label} container endpoint/socket changed; refusing rotation").into());
    }
    Ok(())
}

fn validate_worker_launch(team: &Team, spec: &Role, dir: &Path, shared: &Shared) -> Result<()> {
    if let Some(policy) = &spec.tool_policy {
        policy
            .validate_role(&spec.agent, &spec.agent_args, &spec.cwd)
            .map_err(|error| format!("role {} tool policy invalid: {error}", spec.role))?;
    }
    let mut config = team.launch_config(spec, dir, None, shared)?;
    config.resolve_target()?;
    config.validate()
}

fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn next_rotation_seq(rotations_dir: &Path) -> Result<u64> {
    let Some(meta) = symlink_meta_if_present(rotations_dir)? else {
        return Ok(1);
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "rotations path is not a regular directory: {}",
            rotations_dir.display()
        )
        .into());
    }
    max_seq_in_dir(rotations_dir)?
        .checked_add(1)
        .ok_or_else(|| "rotation sequence overflow".into())
}

fn max_seq_in_dir(rotations_dir: &Path) -> Result<u64> {
    let mut max_seq = 0u64;
    for entry in fs::read_dir(rotations_dir)? {
        let name = entry?.file_name();
        if let Some(seq) = name.to_str().and_then(|s| s.parse::<u64>().ok()) {
            max_seq = max_seq.max(seq);
        }
    }
    Ok(max_seq)
}

fn symlink_meta_if_present(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn stop_old_worker(
    prep: &Prepared,
    dir: &Path,
    operate: &mut impl FnMut(&Path) -> Result<Record>,
) -> Result<Value> {
    let worker = &prep.spec.role;
    let value = stop::stop_role(&prep.team, dir, worker, operate).map_err(|error| {
        format!(
            "team {} role {worker} rotate failed at stop stage (previous instance {}; original role state retained; do not retry blindly): {error}",
            dir.display(),
            prep.old_instance
        )
    })?;
    verify_stopped_record(dir, worker, &prep.old_instance)?;
    Ok(value)
}

fn verify_stopped_record(dir: &Path, worker: &str, old_instance: &str) -> Result<()> {
    let record = Record::load(&launch_root(dir, worker))?;
    if !record.phase.is_stopped() {
        return Err(format!(
            "team {} role {worker} stop ended in non-stopped phase {:?} (previous instance {old_instance}; original role state retained; do not retry blindly)",
            dir.display(),
            record.phase
        )
        .into());
    }
    Ok(())
}

fn archive_generation(dir: &Path, prep: &Prepared) -> Result<PathBuf> {
    let root = role_dir(dir, &prep.spec.role);
    let archive = root.join("rotations").join(prep.seq.to_string());
    run_archive_step(dir, prep, &archive, "create archive directory", || {
        create_archive_dir(&root, &archive)
    })?;
    move_role_artifacts(dir, prep, &root, &archive)?;
    run_archive_step(dir, prep, &archive, "archive owner binding", || {
        archive_owner_binding(
            &archive,
            &prep.owner_binding_path,
            prep.owner_binding_snapshot.as_deref(),
        )
    })?;
    Ok(archive)
}

fn run_archive_step<T>(
    dir: &Path,
    prep: &Prepared,
    archive: &Path,
    step: &str,
    op: impl FnOnce() -> Result<T>,
) -> Result<T> {
    op().map_err(|error| {
        format!(
            "team {} role {} rotate stopped previous instance {} but archive to {} failed at step '{step}' (partial files may exist; new session not launched; do not retry blindly): {error}",
            dir.display(),
            prep.spec.role,
            prep.old_instance,
            archive.display()
        )
        .into()
    })
}

fn create_archive_dir(root: &Path, archive: &Path) -> Result<()> {
    let rotations = root.join("rotations");
    ensure_rotations_dir(&rotations)?;
    new_dir(archive)
}

fn move_role_artifacts(dir: &Path, prep: &Prepared, root: &Path, archive: &Path) -> Result<()> {
    let _receipt_lock = run_archive_step(dir, prep, archive, "lock receipts", || {
        crate::message::receipt::lock_if_present(&root.join("binding.json"))
    })?;
    move_required_role_files(dir, prep, root, archive)?;
    for name in OPTIONAL_ROLE_FILES {
        run_archive_step(dir, prep, archive, name, || {
            move_if_present(root, archive, name)
        })?;
    }
    Ok(())
}

fn move_required_role_files(
    dir: &Path,
    prep: &Prepared,
    root: &Path,
    archive: &Path,
) -> Result<()> {
    for name in ["context.json", "launch"] {
        run_archive_step(dir, prep, archive, &format!("move {name}"), || {
            move_required(root, archive, name)
        })?;
    }
    Ok(())
}

fn ensure_rotations_dir(path: &Path) -> Result<()> {
    if symlink_meta_if_present(path)?.is_none() {
        new_dir(path)?;
    }
    Ok(())
}

fn move_required(src_dir: &Path, dst_dir: &Path, name: &str) -> Result<()> {
    fs::rename(src_dir.join(name), dst_dir.join(name))?;
    Ok(())
}

fn move_if_present(src_dir: &Path, dst_dir: &Path, name: &str) -> Result<()> {
    let src = src_dir.join(name);
    if symlink_meta_if_present(&src)?.is_some() {
        fs::rename(src, dst_dir.join(name))?;
    }
    Ok(())
}

fn archive_owner_binding(archive: &Path, owner_path: &Path, snapshot: Option<&[u8]>) -> Result<()> {
    let name = owner_path
        .file_name()
        .ok_or("missing owner binding filename")?;
    let dest = archive.join(name);
    if symlink_meta_if_present(owner_path)?.is_some() {
        fs::rename(owner_path, dest)?;
        return Ok(());
    }
    if let Some(bytes) = snapshot {
        model::write_new(&dest, bytes)?;
    }
    Ok(())
}

fn resolve_observed(spec: &Role, provided: Option<Option<String>>) -> Option<String> {
    match provided {
        Some(observed) => observed,
        None => crate::native::observe_agent_version(&spec.agent_executable),
    }
}

fn launch_replacement(
    dir: &Path,
    prep: &Prepared,
    archive_dir: &Path,
    stop_result: Value,
    prompt_delay: Duration,
    observed: Option<String>,
    launch: &mut impl FnMut(Config, &Path) -> Result<Record>,
) -> Result<(Value, Record)> {
    let defer = prompt::should_defer(
        &prep.spec.agent,
        prep.spec.initial_prompt.as_deref(),
        prompt_delay,
    );
    let record = start::start_role_in_dir(
        &prep.team,
        &prep.spec,
        dir,
        &prep.shared,
        observed,
        defer,
        launch,
    )
    .map_err(|error| format_launch_error(dir, prep, archive_dir, error))?;
    verify_launch_accepted(dir, prep, archive_dir, &record)?;
    let result = build_result(dir, prep, archive_dir, stop_result, &record);
    Ok((result, record))
}

fn format_launch_error(
    dir: &Path,
    prep: &Prepared,
    archive_dir: &Path,
    error: Box<dyn std::error::Error>,
) -> String {
    let new_record = launch_root(dir, &prep.spec.role).join("record.json");
    let evidence = launch_evidence_note(&new_record, &prep.spec.role);
    format!(
        "team {} role {} rotate stopped previous instance {} (archived at {}) but new session launch failed ({evidence}; do not retry blindly): {error}",
        dir.display(),
        prep.spec.role,
        prep.old_instance,
        archive_dir.display()
    )
}

fn launch_evidence_note(new_record: &Path, role: &str) -> String {
    if new_record.is_file() {
        return format!("new launch record retained at {}", new_record.display());
    }
    format!("failed during pre-launch preparation before creating roles/{role}/launch/record.json")
}

fn verify_launch_accepted(
    dir: &Path,
    prep: &Prepared,
    archive_dir: &Path,
    record: &Record,
) -> Result<()> {
    if !is_unconfirmed_launch(record) {
        return Ok(());
    }
    let new_record = launch_root(dir, &prep.spec.role).join("record.json");
    Err(format!(
        "team {} role {} rotate stopped previous instance {} (archived at {}) but new session launch admission is unconfirmed (accepted={:?}, request_error={:?}, phase={:?}, handle={:?}, new_instance={:?}; record retained at {}; do not bind or retry blindly)",
        dir.display(),
        prep.spec.role,
        prep.old_instance,
        archive_dir.display(),
        record.accepted,
        record.request_error,
        record.phase,
        record.handle,
        record.config.feedback_instance,
        new_record.display(),
    )
    .into())
}

fn build_result(
    dir: &Path,
    prep: &Prepared,
    archive_dir: &Path,
    stop_result: Value,
    record: &Record,
) -> Value {
    let mut result = start::role_summary(&prep.spec.role, record);
    if let Some(map) = result.as_object_mut() {
        map.insert("team_dir".into(), json!(dir));
        map.insert("team".into(), json!(prep.team.team));
        map.insert("agent".into(), json!(prep.spec.agent));
        map.insert("runtime".into(), json!(prep.team.runtime));
        map.insert("rotation".into(), json!(prep.seq));
        map.insert("archive_dir".into(), json!(archive_dir));
        map.insert("previous_instance".into(), json!(prep.old_instance));
        map.insert("previous_session".into(), json!(prep.old_session));
        map.insert("previous_handle".into(), json!(prep.old_handle));
        map.insert("stop_result".into(), stop_result);
        map.insert(
            "next_step".into(),
            json!(format!(
                "after native session registers, run: crewmoor team bind {} {}",
                dir.display(),
                prep.spec.role
            )),
        );
    }
    result
}

fn finish_deferred_prompt<N, P>(
    dir: &Path,
    spec: &Role,
    result: Value,
    record: Record,
    prompt_delay: Duration,
    clock: &mut Clock<N, P>,
    send_prompt: &mut impl FnMut(&Record, &str) -> Result<()>,
) -> Result<Value>
where
    N: FnMut() -> Instant,
    P: FnMut(Duration),
{
    let Some(text) = deferred_prompt_text(spec, &record, prompt_delay) else {
        return Ok(result);
    };
    let mut roles = [result];
    let deferred = vec![prompt::Deferred {
        index: 0,
        role: spec.role.clone(),
        record,
        prompt: text.to_owned(),
        launched_at: (clock.now)(),
    }];
    prompt::deliver_all(
        dir,
        deferred,
        &mut roles,
        prompt_delay,
        &mut clock.now,
        &mut clock.pause,
        send_prompt,
    )?;
    let [updated] = roles;
    Ok(updated)
}

fn deferred_prompt_text<'a>(
    spec: &'a Role,
    record: &Record,
    prompt_delay: Duration,
) -> Option<&'a str> {
    let defer = prompt::should_defer(&spec.agent, spec.initial_prompt.as_deref(), prompt_delay);
    (defer && record.accepted == Some(true))
        .then_some(spec.initial_prompt.as_deref())
        .flatten()
}

/// Format a rotation result into a single concise human/agent line.
pub fn format_compact(result: &Value) -> String {
    let role = field_str(result, "role");
    let agent = field_str(result, "agent");
    let seq = result["rotation"].as_u64().unwrap_or(0);
    let old_inst = field_str(result, "previous_instance");
    let new_inst = field_str(result, "feedback_instance");
    let old_handle = field_str(result, "previous_handle");
    let new_handle = field_str(result, "handle");
    let phase = field_str(result, "phase");
    let archive = field_str(result, "archive_dir");
    format!(
        "{role} ({agent}) rotation={seq} old_instance={old_inst} new_instance={new_inst} handle={old_handle}->{new_handle} phase={phase} archive={archive}"
    )
}

fn field_str<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("-")
}

pub(super) fn cli(args: &[String]) -> Result<()> {
    let (dir, worker, format) = parse_args(args)?;
    let result = rotate_native(Path::new(dir), worker)?;
    emit_result(&result, format)
}

fn rotate_native(dir: &Path, worker: &str) -> Result<Value> {
    let (team, spec) = load_worker_target(dir, worker)?;
    verify_runtime_version(&team, &mut crate::native::version)?;
    let observed = crate::native::observe_agent_version(&spec.agent_executable);
    let mut clock = Clock {
        now: Instant::now,
        pause: std::thread::sleep,
    };
    let options = RotateOptions {
        prompt_delay: prompt::delay(),
        observed: Some(observed.clone()),
    };
    let mut stop_fn = |root: &Path| crate::engine::operate("stop", root);
    let mut launch_fn = |cfg: Config, root: &Path| {
        crate::engine::launch_native_observed(cfg, root, observed.clone())
    };
    let mut deliver_fn = prompt::deliver_native;
    let mut ops = Ops {
        operate: &mut stop_fn,
        launch: &mut launch_fn,
        send_prompt: &mut deliver_fn,
    };
    rotate_with_options(dir, worker, options, &mut clock, &mut ops)
}

fn verify_runtime_version(
    team: &Team,
    version: &mut impl FnMut(&Path) -> Result<String>,
) -> Result<()> {
    let actual = version(&team.runtime_binary)?;
    if actual != team.runtime_version {
        return Err(format!(
            "runtime version changed since team start: configured {}, actual {actual}; nothing rotated",
            team.runtime_version
        )
        .into());
    }
    Ok(())
}

fn emit_result(result: &Value, format: OutputFormat) -> Result<()> {
    match format {
        OutputFormat::Json => {
            let encoded = serde_json::to_string_pretty(result)?;
            println!("{encoded}");
        }
        OutputFormat::Compact => println!("{}", format_compact(result)),
    }
    Ok(())
}

fn parse_args(args: &[String]) -> Result<(&str, &str, OutputFormat)> {
    let mut format = None;
    let mut positional = Vec::new();
    for arg in args {
        apply_arg(arg, &mut format, &mut positional)?;
    }
    let [dir, worker] = positional.as_slice() else {
        return Err(ROTATE_USAGE.into());
    };
    Ok((dir, worker, format.unwrap_or(OutputFormat::Json)))
}

fn apply_arg<'a>(
    arg: &'a str,
    format: &mut Option<OutputFormat>,
    positional: &mut Vec<&'a str>,
) -> Result<()> {
    if let Some(selected) = parse_format_flag(arg) {
        return set_format(format, selected);
    }
    if arg.starts_with('-') {
        return Err(format!("unknown team rotate option: {arg}").into());
    }
    positional.push(arg);
    Ok(())
}

fn parse_format_flag(arg: &str) -> Option<OutputFormat> {
    match arg {
        "--compact" => Some(OutputFormat::Compact),
        "--json" => Some(OutputFormat::Json),
        _ => None,
    }
}

fn set_format(slot: &mut Option<OutputFormat>, value: OutputFormat) -> Result<()> {
    if slot.is_some() {
        return Err("duplicate or conflicting output format option".into());
    }
    *slot = Some(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_handles_json_compact_and_rejects_invalid_forms() {
        let plain = ["/team", "audit"].map(String::from);
        assert_eq!(
            parse_args(&plain).unwrap(),
            ("/team", "audit", OutputFormat::Json)
        );

        let compact = ["/team", "audit", "--compact"].map(String::from);
        assert_eq!(
            parse_args(&compact).unwrap(),
            ("/team", "audit", OutputFormat::Compact)
        );

        let json_first = ["--json", "/team", "audit"].map(String::from);
        assert_eq!(
            parse_args(&json_first).unwrap(),
            ("/team", "audit", OutputFormat::Json)
        );

        for bad in [
            vec![],
            ["/team"].map(String::from).into(),
            ["/team", "audit", "extra"].map(String::from).into(),
            ["/team", "audit", "--unknown"].map(String::from).into(),
            ["/team", "audit", "--compact", "--json"]
                .map(String::from)
                .into(),
            ["/team", "audit", "--compact", "--compact"]
                .map(String::from)
                .into(),
        ] {
            assert!(parse_args(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn format_compact_and_emit_result_render_key_rotation_fields() {
        let value = json!({
            "role": "audit",
            "agent": "codex",
            "rotation": 2,
            "previous_instance": "old111",
            "feedback_instance": "new222",
            "previous_handle": "t1",
            "handle": "t2",
            "phase": "observed",
            "archive_dir": "/tmp/team/roles/audit/rotations/2"
        });
        assert_eq!(
            format_compact(&value),
            "audit (codex) rotation=2 old_instance=old111 new_instance=new222 handle=t1->t2 phase=observed archive=/tmp/team/roles/audit/rotations/2"
        );
        emit_result(&value, OutputFormat::Json).unwrap();
        emit_result(&value, OutputFormat::Compact).unwrap();
    }

    #[test]
    fn next_rotation_seq_increments_and_rejects_non_dir_or_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let rotations = tmp.path().join("rotations");
        assert_eq!(next_rotation_seq(&rotations).unwrap(), 1);

        fs::create_dir(&rotations).unwrap();
        assert_eq!(next_rotation_seq(&rotations).unwrap(), 1);
        fs::create_dir(rotations.join("1")).unwrap();
        fs::create_dir(rotations.join("3")).unwrap();
        fs::write(rotations.join("note.txt"), "ignored").unwrap();
        assert_eq!(next_rotation_seq(&rotations).unwrap(), 4);

        let file_path = tmp.path().join("not-a-dir");
        fs::write(&file_path, "x").unwrap();
        assert!(next_rotation_seq(&file_path).is_err());

        let link_path = tmp.path().join("sym-rotations");
        std::os::unix::fs::symlink(&rotations, &link_path).unwrap();
        assert!(next_rotation_seq(&link_path).is_err());
    }

    #[test]
    fn verify_runtime_version_accepts_match_and_rejects_drift() {
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/team-tui.toml");
        let team = super::super::read(&example).unwrap();
        let expected = team.runtime_version.clone();
        verify_runtime_version(&team, &mut |_| Ok(expected.clone())).unwrap();
        let err = verify_runtime_version(&team, &mut |_| Ok("herdr 9.9.9".into()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("runtime version changed"), "{err}");
    }
}
