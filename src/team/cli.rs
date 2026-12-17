use super::{
    AntigravityPacing, Clock, bind, compact, constraint, generate, load, preflight, prompt, read,
    start, stop, tabs,
};
use crate::{Result, message, record::Record};
use serde_json::Value;
use std::{path::Path, time::Instant};

pub(super) const USAGE: &str = "usage: crewmoor team generate TEMPLATE [--output NEW_TEAM.toml] | start CONFIG STATE | bind TEAM_DIR WORKER | stop TEAM_DIR | compact TEAM_DIR ROLE | constraint TEAM_DIR ROLE TEXT_FILE | rename-tabs TEAM_DIR";

pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    if cmd == "generate" {
        return generate::cli(rest);
    }
    let value = dispatch(cmd, rest)?;
    let encoded = serde_json::to_string_pretty(&value)?;
    println!("{encoded}");
    Ok(())
}
fn dispatch(cmd: &str, rest: &[String]) -> Result<Value> {
    match cmd {
        "start" => start_cli(rest),
        "bind" => bind_cli(rest),
        "stop" => stop_cli(rest),
        "compact" => compact_cli(rest),
        "constraint" => constraint::cli(rest),
        "rename-tabs" => tabs::cli(rest),
        _ => Err(USAGE.into()),
    }
}
fn start_cli(args: &[String]) -> Result<Value> {
    let [config, state] = args else {
        return Err(USAGE.into());
    };
    start_native(config, state)
}
fn bind_cli(args: &[String]) -> Result<Value> {
    let [dir, worker] = args else {
        return Err(USAGE.into());
    };
    let dir = Path::new(dir);
    let result = bind(dir, worker, &message::Native)?;
    if let Ok(team) = load(dir) {
        tabs::best_effort_for_roles(dir, &[&team.dispatcher, worker]);
    }
    Ok(result)
}
fn stop_cli(args: &[String]) -> Result<Value> {
    let [dir] = args else {
        return Err(USAGE.into());
    };
    stop(Path::new(dir), &mut stop_native)
}
fn compact_cli(args: &[String]) -> Result<Value> {
    let [dir, role] = args else {
        return Err(USAGE.into());
    };
    compact(Path::new(dir), role, &message::Native)
}
fn start_native(config: &str, state: &str) -> Result<Value> {
    let team = read(Path::new(config))?;
    preflight(&team, &mut crate::native::version)?;
    let mut clock = Clock {
        now: Instant::now,
        pause: std::thread::sleep,
    };
    start::start_with_pacing(
        team,
        Path::new(state),
        AntigravityPacing {
            start_stagger: start::antigravity_stagger(),
            prompt_delay: prompt::delay(),
        },
        &mut clock,
        &mut crate::app::layout,
        &mut crate::engine::launch_native,
        &mut prompt::deliver_native,
    )
}
fn stop_native(root: &Path) -> Result<Record> {
    crate::engine::operate("stop", root)
}
