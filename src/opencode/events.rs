//! Native SSE is volatile. Keep exact event names/data and never turn it into hooks.
use super::api::Api;
use crate::{
    Result,
    config::Config,
    feedback::{
        self, Context,
        journal::{self, Appended, Event},
    },
};
use serde_json::Value;
use std::{
    fs::TryLockError,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    time::Duration,
};

const FORWARD_QUEUE_CAPACITY: usize = 32;
const SSE_LIMIT: usize = 1_048_576;

pub struct SseHandle {
    done: Receiver<()>,
}

impl SseHandle {
    pub fn join_within(self, limit: Duration) -> bool {
        self.done.recv_timeout(limit).is_ok()
    }
}

pub fn enroll(config: &Config, context: &Context, session: &Value) -> Result<()> {
    let registry = config
        .feedback_registry
        .as_ref()
        .ok_or("missing feedback_registry")?;
    let id = crate::native::text(session, "/id")?;
    let event = Event {
        received_ms: journal::now()?,
        source: "native-api".into(),
        event: "session.create".into(),
        native_session_id: id,
        native: session.clone(),
        summary: None,
    };
    journal::append(registry, context, &event, true)
}

pub fn start(config: &Config, context: &Context, url: &str, password: &str) -> Result<SseHandle> {
    let response = Api::new(url, password, Duration::from_secs(10))?.stream()?;
    let registry = config.feedback_registry.clone().ok_or("missing registry")?;
    let context = Context {
        instance: context.instance.clone(),
        registration: context.registration.clone(),
    };
    let forward_tx = spawn_forwarder(registry.clone(), context.instance.clone());
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        if let Err(error) = consume(
            &registry,
            &context,
            BufReader::new(response),
            Some(&forward_tx),
        ) {
            eprintln!("OpenCode native SSE ended; gap is not replayed: {error}");
        }
        drop(forward_tx);
        let _ = gap(&registry, &context);
        let _ = done_tx.send(());
    });
    Ok(SseHandle { done: done_rx })
}

fn spawn_forwarder(registry: PathBuf, instance: String) -> SyncSender<Event> {
    let (tx, rx) = mpsc::sync_channel::<Event>(FORWARD_QUEUE_CAPACITY);
    std::thread::spawn(move || drain_forward_queue(&registry, &instance, rx));
    tx
}

fn drain_forward_queue(registry: &Path, instance: &str, rx: Receiver<Event>) {
    for event in rx {
        let _ =
            feedback::forward_native_record(registry, instance, &event, &crate::message::Native);
    }
}

fn consume(
    registry: &Path,
    context: &Context,
    mut reader: impl BufRead,
    forward_tx: Option<&SyncSender<Event>>,
) -> Result<()> {
    let mut data = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        if read_sse_line(&mut reader, &mut line)? == 0 {
            return Ok(());
        }
        if line == "\n" || line == "\r\n" {
            flush_sse(registry, context, &mut data, forward_tx)?;
        } else if let Some(part) = line.strip_prefix("data:") {
            push_sse_data(&mut data, part)?;
        }
    }
}

fn read_sse_line(reader: &mut impl BufRead, line: &mut String) -> Result<usize> {
    let read = std::io::Read::take(reader, (SSE_LIMIT + 1) as u64).read_line(line)?;
    if line.len() > SSE_LIMIT {
        return Err("OpenCode native SSE line exceeds 1 MiB".into());
    }
    Ok(read)
}

fn push_sse_data(data: &mut String, part: &str) -> Result<()> {
    let trimmed = part.trim_end_matches(['\r', '\n']);
    let value = trimmed.strip_prefix(' ').unwrap_or(trimmed);
    if data.len() + value.len() + 1 > SSE_LIMIT {
        return Err("OpenCode native SSE event exceeds 1 MiB".into());
    }
    data.push_str(value);
    data.push('\n');
    Ok(())
}

fn flush_sse(
    registry: &Path,
    context: &Context,
    data: &mut String,
    forward_tx: Option<&SyncSender<Event>>,
) -> Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let payload = std::mem::take(data);
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(());
    };
    record(registry, context, &value, forward_tx)
}

fn record(
    registry: &Path,
    context: &Context,
    value: &Value,
    forward_tx: Option<&SyncSender<Event>>,
) -> Result<()> {
    let Some(kind) = value["type"].as_str() else {
        return Ok(());
    };
    let Some(id) = session_id(value) else {
        return Ok(());
    };
    if !collected(kind) || feedback::registered_session(registry, context)?.as_deref() != Some(id) {
        return Ok(());
    }
    let event = Event {
        received_ms: journal::now()?,
        source: "native-sse".into(),
        event: kind.into(),
        native_session_id: id.into(),
        native: value.clone(),
        summary: None,
    };
    append_and_enqueue(registry, context, &event, should_forward(kind), forward_tx)
}

fn append_and_enqueue(
    registry: &Path,
    context: &Context,
    event: &Event,
    forward: bool,
    forward_tx: Option<&SyncSender<Event>>,
) -> Result<()> {
    match journal::record(registry, context, event, false) {
        Ok(Appended::Recorded(recorded)) => {
            emit_opencode_blocking_escalation(registry, context, &recorded);
            if forward {
                enqueue_forward(registry, context, recorded, forward_tx);
            }
            Ok(())
        }
        Ok(_) => Err("native OpenCode session event refused; binding retained".into()),
        Err(error) if is_transient_lock_error(error.as_ref()) => {
            eprintln!(
                "OpenCode native SSE skipped event {} due to transient journal lock timeout: {error}",
                event.event
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn emit_opencode_blocking_escalation(registry: &Path, context: &Context, event: &Event) {
    let Some(kind) = blocking_escalation_kind(&event.event) else {
        return;
    };
    let event_id = opencode_event_item_id(&event.native).unwrap_or("event");
    let role = context.registration.role.clone();
    let input = crate::escalation::RaiseInput {
        team: context.registration.team.clone(),
        kind,
        dedup_key: format!("{}:{}:{event_id}", kind, context.instance),
        role: role.clone(),
        instance: Some(context.instance.clone()),
        message_id: None,
        summary: format!(
            "OpenCode {} requires intervention on role {role}",
            event.event
        ),
        detail: event.native.clone(),
    };
    crate::escalation::emit_for_worker_instance(registry, &context.instance, input);
}

fn blocking_escalation_kind(event_name: &str) -> Option<crate::escalation::EscalationKind> {
    if event_name.ends_with(".replied") || event_name.ends_with(".cancelled") {
        return None;
    }
    if event_name.starts_with("permission.") {
        return Some(crate::escalation::EscalationKind::OpencodePermission);
    }
    if event_name.starts_with("form.") {
        return Some(crate::escalation::EscalationKind::OpencodeForm);
    }
    None
}

fn opencode_event_item_id(native: &Value) -> Option<&str> {
    native
        .pointer("/data/id")
        .or_else(|| native.pointer("/data/form/id"))
        .or_else(|| native.pointer("/id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn is_transient_lock_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error.is::<TryLockError>()
}

fn enqueue_forward(
    registry: &Path,
    context: &Context,
    event: Event,
    forward_tx: Option<&SyncSender<Event>>,
) {
    let Some(tx) = forward_tx else {
        return;
    };
    if let Err(error) = tx.try_send(event) {
        let (event, reason) = match error {
            TrySendError::Full(event) => (event, "OpenCode SSE forward queue full; dropped"),
            TrySendError::Disconnected(event) => {
                (event, "OpenCode SSE forward worker stopped; dropped")
            }
        };
        eprintln!("{reason}");
        let _ = feedback::note_forward_dropped(registry, &context.instance, &event, reason);
    }
}

fn session_id(value: &Value) -> Option<&str> {
    if value["type"] == "form.created" {
        return value["data"]["form"]["sessionID"].as_str();
    }
    value["data"]["sessionID"].as_str()
}

fn collected(kind: &str) -> bool {
    [
        "session.execution.",
        "session.retry.",
        "permission.",
        "form.",
    ]
    .iter()
    .any(|prefix| kind.starts_with(prefix))
}

/// Only intervention events (permission prompts and forms) interrupt the dispatcher;
/// execution/retry progress stays in the local journal.
fn should_forward(kind: &str) -> bool {
    kind.starts_with("permission.") || kind.starts_with("form.")
}

fn gap(registry: &Path, context: &Context) -> Result<()> {
    let session = feedback::registered_session(registry, context)?
        .ok_or("native session missing at SSE end")?;
    let event = Event {
        received_ms: journal::now()?,
        source: "native-api".into(),
        event: "event.subscribe-ended".into(),
        native_session_id: session,
        native: serde_json::json!({"state":"unknown","volatile":true,"replayed":false}),
        summary: None,
    };
    journal::append(registry, context, &event, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feedback::{Evidence, Registration};
    use serde_json::json;
    use std::io::Cursor;

    fn setup() -> (tempfile::TempDir, Context, Config) {
        let root = tempfile::tempdir().unwrap();
        let context = feedback::register(
            root.path(),
            Registration {
                team: "native-regression".into(),
                role: "probe".into(),
                task: "unit".into(),
                cwd: root.path().into(),
                agent: crate::config::AgentKind::OpenCode,
                agent_version: Some("opencode v2.2.5".into()),
                evidence: Evidence::Synthetic,
                native_session_id: Some("ses_A".into()),
            },
        )
        .unwrap();
        let config=serde_json::from_value(json!({"team":"native-regression","role":"probe","runtime":"core","cwd":root.path(),"store":root.path().join("store"),"runtime_binary":"/unused/hc","runtime_version":"hc 0.1.17","agent":"opencode","agent_executable":"/unused/opencode.exe","agent_version":"opencode v2.2.5","feedback_registry":root.path(),"feedback_instance":context.instance})).unwrap();
        (root, context, config)
    }
    fn stream(values: &[Value]) -> Cursor<String> {
        let mut wire = String::from(": native keepalive\n\n");
        for value in values {
            wire.push_str(&format!("event: message\ndata: {value}\n\n"));
        }
        Cursor::new(wire)
    }
    #[test]
    fn exact_native_event_names_and_payloads_survive_without_manufactured_hooks() {
        let (root, context, config) = setup();
        let fact = json!({"id":"ses_A","native_field":{"中文":"引号\"和路径\\及\n换行"}});
        enroll(&config, &context, &fact).unwrap();
        let events = [
            json!({"id":"evt_one","created":1,"type":"session.execution.interrupted","data":{"sessionID":"ses_A","reason":"user"}}),
            json!({"id":"evt_two","created":2,"type":"permission.asked","data":{"id":"permission_one","sessionID":"ses_A","action":"edit","resources":["/owned/file"],"message":"中文 \"引号\" \\路径\n换行"}}),
        ];
        let (tx, rx) = mpsc::sync_channel(4);
        consume(root.path(), &context, stream(&events), Some(&tx)).unwrap();
        let queued = rx.try_recv().unwrap();
        assert_eq!(queued.event, "permission.asked");
        assert!(rx.try_recv().is_err());
        let shown = feedback::show(root.path(), &context.instance).unwrap();
        assert_eq!(shown["events"][0]["event"], "session.create");
        assert_eq!(shown["events"][0]["native"], fact);
        assert_eq!(shown["events"][1]["native"], events[0]);
        assert_eq!(shown["latest_native_event"]["native"], events[1]);
        assert!(!should_forward("session.execution.interrupted"));
        assert!(!should_forward("session.retry.scheduled"));
        assert!(should_forward("permission.asked"));
        assert!(should_forward("form.created"));
        assert_eq!(shown["agent_state"], "unknown");
        gap(root.path(), &context).unwrap();
        let ended = feedback::show(root.path(), &context.instance).unwrap();
        assert_eq!(
            ended["latest_native_event"]["event"],
            "event.subscribe-ended"
        );
        assert_eq!(ended["latest_native_event"]["native"]["replayed"], false);
    }
    #[test]
    fn real_v2_nested_form_owner_is_used_and_global_or_foreign_forms_do_not_bind() {
        let (root, context, _) = setup();
        // Form.Created has data.form, unlike Permission and execution events.
        let form = json!({"type":"form.created","data":{"form":{"id":"form_one","sessionID":"ses_A","title":"Question","fields":[{"type":"string","key":"answer","title":"Answer"}]}}});
        let mut foreign = form.clone();
        foreign["data"]["form"]["sessionID"] = json!("ses_B");
        let mut global = form.clone();
        global["data"]["form"]["sessionID"] = json!("global");
        let events = [
            json!({"type":"server.connected","data":{}}),
            json!({"data":{"sessionID":"ses_A"}}),
            foreign,
            global,
            form.clone(),
            json!({"type":"session.text.delta","data":{"sessionID":"ses_A","text":"not collected"}}),
        ];
        consume(root.path(), &context, stream(&events), None).unwrap();
        let shown = feedback::show(root.path(), &context.instance).unwrap();
        assert_eq!(shown["events"].as_array().unwrap().len(), 1);
        assert_eq!(shown["latest_native_event"]["native"], form);
        assert!(shown["latest_session_rejection"].is_null());
        assert_eq!(
            feedback::registered_session(root.path(), &context)
                .unwrap()
                .as_deref(),
            Some("ses_A")
        );
    }
    #[test]
    fn heartbeat_frames_full_queue_and_transient_lock_do_not_abort_sse_stream() {
        let (root, context, mut config) = setup();
        let valid = json!({"type":"permission.asked","data":{"id":"p1","sessionID":"ses_A"}});
        let wire = format!("data: ping\n\ndata:   \n\ndata: {valid}\n\n");
        let (tx, _rx) = mpsc::sync_channel(1);
        // Pre-fill bounded queue so enqueue_forward drops without blocking consume.
        tx.try_send(Event {
            received_ms: 1,
            source: "native-sse".into(),
            event: "permission.asked".into(),
            native_session_id: "ses_A".into(),
            native: valid.clone(),
            summary: None,
        })
        .unwrap();
        consume(root.path(), &context, Cursor::new(wire), Some(&tx)).unwrap();
        let shown = feedback::show(root.path(), &context.instance).unwrap();
        assert_eq!(shown["events"].as_array().unwrap().len(), 2);
        assert_eq!(shown["events"][0]["event"], "permission.asked");
        assert_eq!(shown["events"][1]["source"], "native-hook-unconfirmed");

        // Hold instance operation.lock so journal::record hits TryLockError::WouldBlock.
        let inst_dir = feedback::model::instance_dir(root.path(), &context.instance).unwrap();
        let _held = crate::record::Lock::take(&inst_dir).unwrap();
        let wire_locked = format!("data: {valid}\n\n");
        consume(root.path(), &context, Cursor::new(wire_locked), None).unwrap();
        drop(_held);

        let oversized = format!("data: {}\n\n", "a".repeat(SSE_LIMIT + 8));
        assert!(consume(root.path(), &context, Cursor::new(oversized), None).is_err());
        config.feedback_registry = None;
        assert!(enroll(&config, &context, &json!({"id":"ses_A"})).is_err());

        // Exercise disconnected queue drop and drain_forward_queue -> feedback::forward_native_record.
        let (closed_tx, closed_rx) = mpsc::sync_channel(1);
        drop(closed_rx);
        let wire_disc = format!("data: {valid}\n\n");
        consume(
            root.path(),
            &context,
            Cursor::new(wire_disc),
            Some(&closed_tx),
        )
        .unwrap();

        let (fwd_tx, fwd_rx) = mpsc::sync_channel(2);
        let sample = Event {
            received_ms: 2,
            source: "native-sse".into(),
            event: "permission.asked".into(),
            native_session_id: "ses_A".into(),
            native: valid,
            summary: None,
        };
        fwd_tx.try_send(sample.clone()).unwrap();
        drop(fwd_tx);
        drain_forward_queue(root.path(), &context.instance, fwd_rx);
        // Also cover forward_native_record error -> note_unconfirmed branch with a broken binding ref.
        let ref_path = inst_dir.join("binding-ref.json");
        std::fs::write(&ref_path, b"not json").unwrap();
        feedback::forward_native_record(
            root.path(),
            &context.instance,
            &sample,
            &crate::message::Native,
        )
        .unwrap();
    }
}
