use super::{Binding, Message, Native};
use crate::{Result, feedback::model::write_new};
use std::{fs, path::Path};

const USAGE: &str = "usage: crewmoor message bind CONFIG NEW_BINDING | send [--compact|--json] BINDING MESSAGE | source BINDING TEAM_DIR";

pub fn cli(args: &[String]) -> Result<()> {
    if crate::engine::print_help(args, USAGE) {
        return Ok(());
    }
    match args {
        [cmd, config, binding] if cmd == "bind" => bind(config, binding),
        [cmd, rest @ ..] if cmd == "send" => send_args(rest),
        [cmd, binding, dir] if cmd == "source" => source(binding, dir),
        _ => Err(USAGE.into()),
    }
}
fn send_args(args: &[String]) -> Result<()> {
    let (compact, binding, message) = match args {
        [binding, message] => (false, binding.as_str(), message.as_str()),
        [first, second, third] => parse_flagged_send(first, second, third)?,
        _ => return Err(USAGE.into()),
    };
    send(binding, message, compact)
}
fn parse_flagged_send<'a>(
    first: &'a str,
    second: &'a str,
    third: &'a str,
) -> Result<(bool, &'a str, &'a str)> {
    if let Some(compact) = send_format_flag(first) {
        return Ok((compact, second, third));
    }
    if let Some(compact) = send_format_flag(third) {
        return Ok((compact, first, second));
    }
    Err(USAGE.into())
}
fn send_format_flag(flag: &str) -> Option<bool> {
    match flag {
        "--compact" => Some(true),
        "--json" => Some(false),
        _ => None,
    }
}
fn bind(config: &str, binding: &str) -> Result<()> {
    let binding = Path::new(binding);
    crate::config::absolute(binding)?;
    let config = serde_json::from_slice(&fs::read(config)?)?;
    let result = Binding::bind(config, &Native)?;
    write_new(binding, &serde_json::to_vec_pretty(&result)?)?;
    print(&result)
}
fn send(binding: &str, message: &str, compact: bool) -> Result<()> {
    let binding: Binding = serde_json::from_slice(&fs::read(binding)?)?;
    let message: Message = serde_json::from_slice(&fs::read(message)?)?;
    emit_send(&message, super::send(&binding, &message, &Native), compact)
}
fn emit_send(message: &Message, result: Result<super::Receipt<'_>>, compact: bool) -> Result<()> {
    if !compact {
        return print(&result?);
    }
    match result {
        Ok(receipt) => {
            println!("{}", super::format_receipt(&receipt));
            Ok(())
        }
        Err(error) => Err(super::format::format_send_error_ref(message, error.as_ref()).into()),
    }
}
fn source(path: &str, dir: &str) -> Result<()> {
    let path = Path::new(path);
    crate::config::absolute(path)?;
    let mut document: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let mut binding: Binding = serde_json::from_value(document.clone())?;
    binding.attach_source(Path::new(dir).join("team.json"))?;
    document["config"]["team_config"] = serde_json::to_value(&binding.config.team_config)?;
    replace_binding(path, &document)?;
    print(&binding)
}
/// Persist the preserved binding document through the existing atomic replacement helper.
fn replace_binding(path: &Path, document: &serde_json::Value) -> Result<()> {
    let parent = path.parent().ok_or("binding parent missing")?;
    let file = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid binding filename")?;
    crate::issue::replace(parent, file, &serde_json::to_vec_pretty(document)?)
}
fn print(value: &impl serde::Serialize) -> Result<()> {
    let encoded = serde_json::to_string_pretty(value)?;
    println!("{encoded}");
    Ok(())
}
