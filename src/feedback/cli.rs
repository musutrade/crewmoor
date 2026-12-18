use super::{INSTANCE_ENV, event, model};
use crate::{Result, config::AgentKind};
use std::{fs, io::Read, path::Path, time::Duration};

const USAGE: &str = "usage: crewmoor feedback register REGISTRY CONFIG | hook AGENT REGISTRY [--stop|--deliver] | show REGISTRY INSTANCE [--summary] | repair REGISTRY INSTANCE | report REGISTRY INSTANCE SESSION agent|skill TYPE SUMMARY | hooks plan|apply|rollback ...";

pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    match args.split_first() {
        Some((cmd, rest)) if cmd == "hooks" => hooks(rest),
        _ => records(args),
    }
}
fn records(args: &[String]) -> Result<()> {
    let (command, rest) = args.split_first().ok_or("missing feedback command")?;
    match command.as_str() {
        "register" => register(rest),
        "hook" => receive_command(rest),
        "show" => show(rest),
        "repair" => repair(rest),
        "report" => report(rest),
        _ => Err("unknown feedback command".into()),
    }
}
fn register(args: &[String]) -> Result<()> {
    match args {
        [registry, config] => {
            let registration = serde_json::from_slice(&fs::read(config)?)?;
            print(&model::register(Path::new(registry), registration)?)
        }
        _ => Err("usage: feedback register REGISTRY CONFIG".into()),
    }
}
fn receive_command(args: &[String]) -> Result<()> {
    match args {
        [agent, registry] => hook(agent, Path::new(registry), false),
        [agent, registry, flag] if agent == "antigravity" && flag == "--stop" => {
            hook(agent, Path::new(registry), true);
        }
        [agent, registry, flag] if agent == "antigravity" && flag == "--deliver" => {
            return crate::message::antigravity::hook(Path::new(registry));
        }
        _ => return Err("usage: feedback hook AGENT REGISTRY".into()),
    }
    Ok(())
}
fn show(args: &[String]) -> Result<()> {
    let (registry, instance, summary) = parse_show_args(args)?;
    if summary {
        return show_summary_cli(Path::new(registry), instance);
    }
    print(&super::show(Path::new(registry), instance)?)
}
fn show_summary_cli(registry: &Path, instance: &str) -> Result<()> {
    let summary = super::show_summary(registry, instance)?;
    print(&summary)?;
    if summary.incomplete {
        return Err(format!("feedback summary incomplete: {}", summary.errors.join("; ")).into());
    }
    Ok(())
}
fn parse_show_args(args: &[String]) -> Result<(&str, &str, bool)> {
    let mut summary = false;
    let mut positional = Vec::new();
    for arg in args {
        apply_show_arg(arg, &mut summary, &mut positional)?;
    }
    let [registry, instance] = positional.as_slice() else {
        return Err("usage: feedback show REGISTRY INSTANCE [--summary]".into());
    };
    Ok((registry, instance, summary))
}
fn apply_show_arg<'a>(
    arg: &'a str,
    summary: &mut bool,
    positional: &mut Vec<&'a str>,
) -> Result<()> {
    if arg == "--summary" {
        return mark_summary_flag(summary);
    }
    if arg.starts_with('-') {
        return Err(format!("unknown feedback show option: {arg}").into());
    }
    positional.push(arg);
    Ok(())
}
fn mark_summary_flag(summary: &mut bool) -> Result<()> {
    if *summary {
        return Err("duplicate option: --summary".into());
    }
    *summary = true;
    Ok(())
}
fn repair(args: &[String]) -> Result<()> {
    let [registry, instance] = args else {
        return Err("usage: feedback repair REGISTRY INSTANCE".into());
    };
    print(&super::repair(Path::new(registry), instance)?)
}
fn report(args: &[String]) -> Result<()> {
    match args {
        [registry, instance, session, source, kind, summary] => event::report(
            Path::new(registry),
            instance,
            session,
            source,
            kind,
            summary,
        ),
        _ => {
            Err("usage: feedback report REGISTRY INSTANCE SESSION agent|skill TYPE SUMMARY".into())
        }
    }
}
fn hooks(args: &[String]) -> Result<()> {
    let (command, rest) = args.split_first().ok_or("missing hooks command")?;
    match command.as_str() {
        "plan" => plan(rest),
        "apply" => apply(rest, false),
        "rollback" => apply(rest, true),
        _ => Err("unknown user hooks command".into()),
    }
}
fn plan(args: &[String]) -> Result<()> {
    match args {
        [agent, action, registry, binary, directory] => {
            let agent: AgentKind = serde_json::from_value(agent.as_str().into())?;
            print(&super::install::preview(
                agent,
                action,
                Path::new(registry),
                Path::new(binary),
                Path::new(directory),
            )?)
        }
        _ => Err(
            "usage: feedback hooks plan AGENT install|uninstall REGISTRY BINARY NEW_PLAN_DIR"
                .into(),
        ),
    }
}
fn apply(args: &[String], rollback: bool) -> Result<()> {
    let [directory] = args else {
        return Err("supply one user hooks plan directory".into());
    };
    print(&super::install::apply(Path::new(directory), rollback)?)
}
fn print(value: &impl serde::Serialize) -> Result<()> {
    let encoded = serde_json::to_string_pretty(value)?;
    println!("{encoded}");
    Ok(())
}
fn hook(agent: &str, registry: &Path, stop: bool) {
    // No CrewMoor marker: do not read stdin, look up sessions, or collect anything.
    if let Some(instance) = std::env::var_os(INSTANCE_ENV)
        && !receive(agent, registry, &instance.to_string_lossy())
    {
        eprintln!("CrewMoor feedback not recorded; task is not replayed");
    }
    if stop {
        // Antigravity requires a decision field. Preserve the native stop.
        println!(r#"{{"decision":"stop"}}"#);
    } else {
        println!("{{}}");
    }
}
/// Forwarding budget env var; value in milliseconds. Falls back to `DEFAULT_FORWARD_BUDGET_MS`.
pub const FORWARD_BUDGET_ENV: &str = "CREWMOOR_FORWARD_BUDGET_MS";
const DEFAULT_FORWARD_BUDGET_MS: u64 = 8000;
fn forward_budget() -> Duration {
    std::env::var(FORWARD_BUDGET_ENV)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_millis(DEFAULT_FORWARD_BUDGET_MS))
}
/// Installed Antigravity hooks have a fixed 10 s outer timeout; cap the internal budget at 8 s
/// while honoring shorter overrides so revocation, unconfirmed notes and native replies finish.
pub(crate) fn antigravity_forward_budget() -> Duration {
    cap_antigravity_budget(forward_budget())
}
fn cap_antigravity_budget(budget: Duration) -> Duration {
    budget.min(Duration::from_millis(DEFAULT_FORWARD_BUDGET_MS))
}
fn budget_for(agent: &str) -> Duration {
    if agent == "antigravity" {
        antigravity_forward_budget()
    } else {
        forward_budget()
    }
}
fn receive(agent: &str, registry: &Path, instance: &str) -> bool {
    // All native calls of this worker forward share one deadline.
    let deadline = std::time::Instant::now() + budget_for(agent);
    let transport = crate::message::Bounded::until(deadline);
    // An unknown or mismatched context never reads stdin.
    let Ok(context) = super::associated_context(agent, registry, instance) else {
        return false;
    };
    let mut bytes = Vec::new();
    let read = std::io::stdin().take(1_048_577).read_to_end(&mut bytes);
    if read.is_err() {
        let _ = super::journal::refuse(registry, instance, "unknown", "input-unreadable");
        return false;
    }
    if bytes.len() > 1_048_576 {
        let _ = super::journal::refuse(registry, instance, "unknown", "input-too-large");
        return false;
    }
    let outcome = super::process_hook_context(&context, registry, &bytes, &transport);
    if let Some(error) = outcome.forward_error {
        eprintln!("CrewMoor forward unconfirmed; not resent: {error}");
    }
    outcome.recorded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_budget_caps_oversized_values_and_preserves_shorter_overrides() {
        assert_eq!(
            cap_antigravity_budget(Duration::from_millis(25_000)),
            Duration::from_millis(DEFAULT_FORWARD_BUDGET_MS)
        );
        assert_eq!(
            cap_antigravity_budget(Duration::from_millis(1_500)),
            Duration::from_millis(1_500)
        );
    }
}
