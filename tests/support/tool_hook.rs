//! Protocol-only acknowledgement and synthetic store fixture for adapter tests.
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path};

pub fn dispatch(args: &[String]) -> Option<crewmoor::Result<()>> {
    let outcome = route(args)?;
    if let Err(error) = &outcome {
        eprintln!("{error}");
    }
    Some(outcome)
}

fn route(args: &[String]) -> Option<crewmoor::Result<()>> {
    let cmd = args.get(1).map(String::as_str)?;
    match cmd {
        "validate" => Some(Ok(())),
        "antigravity-hook" => {
            println!("{{\"decision\":\"deny\"}}");
            Some(Ok(()))
        }
        "rules-update" => Some(rules_update(args)),
        "compat-hook" => Some(compat(false)),
        "compat-bridge" => Some(compat(true)),
        _ => route_session(cmd, args),
    }
}

fn route_session(cmd: &str, args: &[String]) -> Option<crewmoor::Result<()>> {
    if cmd.starts_with("session-") || cmd.starts_with("codex-session-") {
        Some(session_control(cmd, args))
    } else {
        None
    }
}

fn read_stdin_json() -> crewmoor::Result<Value> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text)?)
}

fn rules_update(args: &[String]) -> crewmoor::Result<()> {
    let dest = Path::new(args.get(2).ok_or("missing rules-update dest")?);
    let src = Path::new(args.get(3).ok_or("missing rules-update source")?);
    let doc = read_json_file(src)?;
    validate_allow_entries(&doc)?;
    fs::write(dest, serde_json::to_vec_pretty(&doc)?)?;
    Ok(())
}

fn read_json_file(path: &Path) -> crewmoor::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn validate_allow_entries(doc: &Value) -> crewmoor::Result<()> {
    let Some(list) = doc.get("allow").and_then(Value::as_array) else {
        return Ok(());
    };
    for entry in list {
        let items: Vec<&str> = entry
            .as_array()
            .ok_or("allow entry must be array")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if items == ["cargo", "test"] || items.contains(&"--workspace") {
            return Err("broad test sweep is not permitted in allow".into());
        }
    }
    Ok(())
}

fn session_control(cmd: &str, args: &[String]) -> crewmoor::Result<()> {
    let store_dir = Path::new(args.get(2).ok_or("missing session store")?);
    let (host, op) = parse_session_op(cmd);
    check_simulated_failure(store_dir, cmd, op)?;
    let output = execute_session_op(store_dir, host, op)?;
    println!("{output}");
    Ok(())
}

fn check_simulated_failure(store_dir: &Path, cmd: &str, op: &str) -> crewmoor::Result<()> {
    if store_dir.join(format!("fail-{op}")).exists() {
        return Err(format!("simulated {cmd} failure").into());
    }
    Ok(())
}

fn execute_session_op(store_dir: &Path, host: &str, op: &str) -> crewmoor::Result<Value> {
    let req = read_stdin_json()?;
    let key = session_key(host, &req)?;
    let _lock = lock_store(store_dir)?;
    let mut store = load_store(store_dir)?;
    let output = run_session_op(op, &mut store, &key, &req)?;
    if op != "session-show" {
        save_store(store_dir, &store)?;
    }
    Ok(output)
}

fn lock_store(dir: &Path) -> crewmoor::Result<fs::File> {
    fs::create_dir_all(dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join("bindings.lock"))?;
    file.lock()?;
    Ok(file)
}

fn parse_session_op(cmd: &str) -> (&'static str, &str) {
    match cmd.strip_prefix("codex-") {
        Some(rest) => ("codex", rest),
        None => ("opencode", cmd),
    }
}

fn run_session_op(op: &str, store: &mut Value, key: &str, req: &Value) -> crewmoor::Result<Value> {
    match op {
        "session-show" => show_entry(store, key),
        "session-bind" => bind_entry(store, key, req),
        "session-update" => update_entry(store, key, req),
        "session-end" => end_entry(store, key, req),
        _ => Err("unknown session operation".into()),
    }
}

fn session_key(host: &str, req: &Value) -> crewmoor::Result<String> {
    let scope = req["scope"].as_str().ok_or("missing scope")?;
    let session = req["session"].as_str().ok_or("missing session")?;
    Ok(serde_json::to_string(&(host, scope, session))?)
}

fn load_store(dir: &Path) -> crewmoor::Result<Value> {
    let path = dir.join("bindings.json");
    if !path.exists() {
        return Ok(json!({"bindings": {}}));
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn save_store(dir: &Path, store: &Value) -> crewmoor::Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join("bindings.json"), serde_json::to_vec_pretty(store)?)?;
    Ok(())
}

fn show_entry(store: &Value, key: &str) -> crewmoor::Result<Value> {
    let entry = store["bindings"].get(key).ok_or("session is unbound")?;
    let mut out = json!({
        "scope": entry["scope"],
        "session": entry["session"],
        "revision": entry["revision"],
        "ended": entry["ended"],
        "rules": entry["rules"],
    });
    for field in ["directory", "verifier", "policy"] {
        if let Some(value) = entry.get(field) {
            out[field] = value.clone();
        }
    }
    Ok(out)
}

fn bind_entry(store: &mut Value, key: &str, req: &Value) -> crewmoor::Result<Value> {
    let bindings = store["bindings"]
        .as_object_mut()
        .ok_or("bindings must be object")?;
    if bindings.contains_key(key) {
        return Err("session already bound".into());
    }
    let mut entry = req.clone();
    entry["revision"] = json!(1);
    entry["ended"] = json!(false);
    bindings.insert(key.into(), entry);
    Ok(json!({"revision": 1}))
}

fn update_entry(store: &mut Value, key: &str, req: &Value) -> crewmoor::Result<Value> {
    let bindings = store["bindings"]
        .as_object_mut()
        .ok_or("bindings must be object")?;
    let current = bindings
        .get(key)
        .ok_or("cannot update an unbound session")?;
    let rev = next_rev(current, req["expected_revision"].as_u64())?;
    let mut entry = req.clone();
    entry["revision"] = json!(rev);
    entry["ended"] = json!(false);
    bindings.insert(key.into(), entry);
    Ok(json!({"revision": rev}))
}

fn end_entry(store: &mut Value, key: &str, req: &Value) -> crewmoor::Result<Value> {
    let bindings = store["bindings"]
        .as_object_mut()
        .ok_or("bindings must be object")?;
    let current = bindings.get_mut(key).ok_or("session is unbound")?;
    let rev = next_rev(current, req["expected_revision"].as_u64())?;
    current["revision"] = json!(rev);
    current["ended"] = json!(true);
    Ok(json!({"revision": rev, "ended": true}))
}

fn next_rev(current: &Value, expected: Option<u64>) -> crewmoor::Result<u64> {
    let rev = current["revision"].as_u64().ok_or("missing revision")?;
    if current["ended"] == true || expected != Some(rev) {
        return Err("session ended or revision conflict".into());
    }
    Ok(rev + 1)
}

fn compat(bridge: bool) -> crewmoor::Result<()> {
    let value = read_stdin_json()?;
    if value["policy"].get("checker").is_some()
        || !value["policy"]["base_dir"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_absolute())
    {
        return Err("legacy adapter did not translate rules".into());
    }
    if bridge {
        println!("{{\"decision\":\"no_match\",\"reason\":null,\"unresolved\":false}}");
    } else {
        println!("{{}}");
    }
    Ok(())
}
