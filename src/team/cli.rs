use super::{
    AntigravityPacing, Clock, allow_rule, bind, bind_all, compact, constraint, generate, load,
    preflight, prompt, read, rotate, start, status, stop, tabs,
};
use crate::{Result, message, record::Record};
use serde_json::Value;
use std::{path::Path, time::Instant};

pub(super) const USAGE: &str = "usage: crewmoor team generate TEMPLATE [--output NEW_TEAM.toml] [--runtime tui|core|orca] [--orca-worktree SELECTOR] [--orca-environment SELECTOR] | start CONFIG STATE | status TEAM_DIR [--compact|--json] | bind TEAM_DIR (WORKER|--all) | rotate TEAM_DIR WORKER [--compact|--json] | stop TEAM_DIR | compact TEAM_DIR ROLE | constraint TEAM_DIR ROLE TEXT_FILE | allow-rule TEAM_DIR ROLE [--skip-source] -- ARGV... | rename-tabs TEAM_DIR";

/// Shared output format selector for `team status` and `team rotate`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OutputFormat {
    Json,
    Compact,
}

/// Parses positional arguments alongside an optional `--compact` or `--json` flag.
pub(super) fn parse_positional_and_format<'a>(
    args: &'a [String],
    cmd: &str,
) -> Result<(Vec<&'a str>, OutputFormat)> {
    let mut format = None;
    let mut positional = Vec::new();
    for arg in args {
        apply_format_arg(arg, &mut format, &mut positional, cmd)?;
    }
    Ok((positional, format.unwrap_or(OutputFormat::Json)))
}

fn apply_format_arg<'a>(
    arg: &'a str,
    format: &mut Option<OutputFormat>,
    positional: &mut Vec<&'a str>,
    cmd: &str,
) -> Result<()> {
    if let Some(selected) = parse_format_flag(arg) {
        return set_format(format, selected);
    }
    if arg.starts_with('-') {
        return Err(format!("unknown team {cmd} option: {arg}").into());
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

pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    run_command(cmd, rest)
}
fn run_command(cmd: &str, rest: &[String]) -> Result<()> {
    match cmd {
        "generate" => generate::cli(rest),
        "status" => status::cli(rest),
        "rotate" => rotate::cli(rest),
        _ => run_json_command(cmd, rest),
    }
}
fn run_json_command(cmd: &str, rest: &[String]) -> Result<()> {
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
        "allow-rule" => allow_rule::cli(rest),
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
    let [dir, target] = args else {
        return Err(USAGE.into());
    };
    let dir = Path::new(dir);
    if target == "--all" {
        return bind_all_cli(dir);
    }
    let result = bind(dir, target, &message::Native)?;
    if let Ok(team) = load(dir) {
        tabs::best_effort_for_roles(dir, &[&team.dispatcher, target]);
    }
    Ok(result)
}
fn bind_all_cli(dir: &Path) -> Result<Value> {
    let result = bind_all(dir, &message::Native)?;
    if result["bound_count"].as_u64().unwrap_or(0) > 0
        && let Ok(team) = load(dir)
    {
        let roles: Vec<&str> = team
            .ordered()
            .into_iter()
            .map(|role| role.role.as_str())
            .collect();
        tabs::best_effort_for_roles(dir, &roles);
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
    let observed = start::observe_agent_versions(&team, &mut crate::native::observe_agent_version);
    let mut clock = Clock {
        now: Instant::now,
        pause: std::thread::sleep,
    };
    start::start_with_observed(
        team,
        Path::new(state),
        start::StartOptions {
            pacing: AntigravityPacing {
                start_stagger: start::antigravity_stagger(),
                prompt_delay: prompt::delay(),
            },
            observed: Some(&observed),
        },
        &mut clock,
        &mut crate::app::layout,
        &mut |cfg, root| {
            let version = start::observed_for(&observed, &cfg.agent_executable);
            crate::engine::launch_native_observed(cfg, root, version)
        },
        &mut prompt::deliver_native,
    )
}
fn stop_native(root: &Path) -> Result<Record> {
    crate::engine::operate("stop", root)
}
